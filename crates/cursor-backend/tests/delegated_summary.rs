//! A delegated worker's summary compaction, against what Go did with a
//! scripted model.

use std::collections::HashMap;

use cursor_backend::delegated_compaction::{
    SummaryEvent, SummaryProvider, SummaryRequest, compact_with_summary, fallback_summary,
    serialize_for_summary, snip_aggressively, summary_input_budget, summary_prompt,
};
use cursor_backend::model::types::{ContentPart, ImageContent, Message, ToolCall, ToolFunction};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn build(specs: &Value) -> Vec<Message> {
    specs
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|spec| {
            let mut message = Message {
                role: text(&spec["role"]).to_string(),
                content: format!(
                    "{}{}",
                    text(&spec["content"]),
                    text(&spec["rep"]).repeat(spec["n"].as_u64().unwrap_or(0) as usize)
                ),
                tool_call_id: text(&spec["id"]).to_string(),
                name: text(&spec["name"]).to_string(),
                reasoning_content: text(&spec["reason"]).to_string(),
                reasoning_signature: text(&spec["sig"]).to_string(),
                ..Message::default()
            };
            for id in spec["calls"].as_array().into_iter().flatten() {
                message.tool_calls.push(ToolCall {
                    id: text(id).to_string(),
                    call_type: "function".to_string(),
                    function: ToolFunction {
                        name: "Read".to_string(),
                        arguments: "{\"path\":\"x\"}".to_string(),
                    },
                    ..ToolCall::default()
                });
            }
            if !text(&spec["part_text"]).is_empty() {
                message.content_parts.push(ContentPart {
                    part_type: "text".to_string(),
                    text: text(&spec["part_text"]).to_string(),
                    image: None,
                });
            }
            if spec["image"] == true {
                message.content_parts.push(ContentPart {
                    part_type: "image".to_string(),
                    text: String::new(),
                    image: Some(ImageContent {
                        mime_type: "image/png".to_string(),
                        path: "p.png".to_string(),
                        data: Vec::new(),
                    }),
                });
            }
            message
        })
        .collect()
}

fn fnv(text: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:x}")
}

fn project(messages: &[Message]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "role": m.role,
                    "hash": fnv(&m.content),
                    "len": m.content.len(),
                    "id": m.tool_call_id,
                    "name": m.name,
                    "calls": m.tool_calls.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// A model that answers from a script, one entry per request.
struct Scripted {
    script: Vec<Value>,
    calls: Vec<Value>,
    used: usize,
}

impl SummaryProvider for Scripted {
    fn stream(
        &mut self,
        request: &SummaryRequest,
        sink: &mut dyn FnMut(SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        self.calls.push(serde_json::json!({
            "id": request.model_call_id,
            "n": request.messages.len(),
            "sys": fnv(&request.messages[0].content),
            "user": fnv(&request.messages[1].content),
            "max": request.max_tokens,
            "sysrole": request.messages[0].role,
            "userrole": request.messages[1].role,
        }));
        let step = self
            .script
            .get(self.used)
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"text": "SUMMARY"}));
        self.used += 1;
        if let Some(error) = step["err"].as_str() {
            return Err(error.to_string());
        }
        if step["tool"] == true {
            return sink(SummaryEvent::ToolLikeCompleted);
        }
        if let Some(error) = step["perr"].as_str() {
            let error = (!error.is_empty()).then(|| error.to_string());
            return sink(SummaryEvent::ProviderError(error));
        }
        let chars: Vec<char> = text(&step["text"]).chars().collect();
        let half = chars.len() / 2;
        sink(SummaryEvent::Text(chars[..half].iter().collect()))?;
        sink(SummaryEvent::Text(chars[half..].iter().collect()))
    }
}

#[test]
fn summary_compaction_matches_go() {
    let mut scenarios: HashMap<String, Value> = HashMap::new();
    for line in include_str!("golden/delegated_compaction.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["op"] == "estimate" {
            scenarios.insert(text(&row["name"]).to_string(), row["specs"].clone());
        }
    }
    let rows: Vec<Value> = include_str!("golden/delegated_summary.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for row in &rows {
        if row["op"] == "scenario" {
            scenarios.insert(text(&row["name"]).to_string(), row["specs"].clone());
        }
    }
    let scripts: Vec<Vec<Value>> = vec![
        vec![],
        vec![serde_json::json!({"err": "boom"})],
        vec![
            serde_json::json!({"err": "boom"}),
            serde_json::json!({"err": "again"}),
        ],
        vec![serde_json::json!({"text": "  spaced 中文  "})],
        vec![serde_json::json!({"text": "   "})],
        vec![serde_json::json!({"tool": true})],
        vec![
            serde_json::json!({"perr": "provider said no"}),
            serde_json::json!({"perr": ""}),
        ],
        vec![
            serde_json::json!({"text": "first"}),
            serde_json::json!({"text": "second"}),
            serde_json::json!({"text": "third"}),
            serde_json::json!({"text": "fourth"}),
        ],
    ];
    let mut compacts = 0;
    for row in &rows {
        let messages = || build(&scenarios[text(&row["name"])]);
        match text(&row["op"]) {
            "scenario" => {}
            "prompt" => {
                assert_eq!(summary_prompt(), text(&row["text"]));
                assert_eq!(fnv(summary_prompt()), text(&row["hash"]));
            }
            "serialize" => assert_eq!(
                serialize_for_summary(&messages()),
                text(&row["out"]),
                "{row}"
            ),
            "fallback_len" => {
                let mut list = vec![
                    ("user", "z", 300),
                    ("assistant", "y", 300),
                    ("user", "x", 300),
                    ("assistant", "w", 300),
                    ("user", "u", 300),
                    ("assistant", "t", 300),
                    ("user", "v", row["last"].as_u64().unwrap() as usize),
                ];
                let msgs: Vec<Message> = list
                    .drain(..)
                    .map(|(role, rep, n)| Message {
                        role: role.to_string(),
                        content: rep.repeat(n),
                        ..Message::default()
                    })
                    .collect();
                let out = fallback_summary(&msgs);
                assert_eq!(out.len() as u64, row["len"].as_u64().unwrap(), "{row}");
                assert_eq!(fnv(&out), text(&row["hash"]), "{row}");
            }
            "fallback" => assert_eq!(fallback_summary(&messages()), text(&row["out"]), "{row}"),
            "aggr" => {
                let mut msgs = messages();
                let changed = snip_aggressively(&mut msgs, row["budget"].as_i64().unwrap());
                assert_eq!(project(&msgs), row["out"], "{row}");
                assert_eq!(changed, row["changed"] == true, "{row}");
            }
            "sbudget" => {
                let window = row["window"].as_i64().unwrap();
                let window = (window >= 0).then_some(window as u32);
                assert_eq!(
                    summary_input_budget(window, row["pass"].as_i64().unwrap()),
                    row["out"].as_i64().unwrap(),
                    "{row}"
                );
            }
            "compact" => {
                compacts += 1;
                let window = row["window"].as_i64().unwrap();
                let window = (window >= 0).then_some(window as u32);
                let mut provider = Scripted {
                    script: scripts[row["script"].as_u64().unwrap() as usize].clone(),
                    calls: Vec::new(),
                    used: 0,
                };
                let (out, changed) = compact_with_summary(
                    &mut provider,
                    " task-1 ",
                    window,
                    messages(),
                    row["budget"].as_i64().unwrap(),
                    0,
                );
                // Go writes "no calls" as null.
                let want = row["calls"].as_array().cloned().unwrap_or_default();
                assert_eq!(provider.calls, want, "{row}");
                assert_eq!(project(&out), row["out"], "{row}");
                assert_eq!(changed, row["changed"] == true, "{row}");
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(compacts >= 700, "only {compacts} compact rows");
}

struct Fixed(Vec<SummaryEvent>, Result<(), String>);

impl SummaryProvider for Fixed {
    fn stream(
        &mut self,
        _request: &SummaryRequest,
        sink: &mut dyn FnMut(SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        for event in self.0.drain(..) {
            sink(event)?;
        }
        self.1.clone()
    }
}

fn one() -> Vec<Message> {
    vec![Message {
        role: "user".to_string(),
        content: "hi".to_string(),
        ..Message::default()
    }]
}

#[test]
fn a_summary_says_why_it_failed() {
    use cursor_backend::delegated_compaction::generate_summary;
    let mut tools = Fixed(vec![SummaryEvent::ToolLikeCompleted], Ok(()));
    assert_eq!(
        generate_summary(&mut tools, &one(), "id").unwrap_err(),
        "compaction summary must not invoke tools"
    );
    let mut said = Fixed(
        vec![SummaryEvent::ProviderError(Some("nope".to_string()))],
        Ok(()),
    );
    assert_eq!(
        generate_summary(&mut said, &one(), "id").unwrap_err(),
        "nope"
    );
    let mut silent = Fixed(vec![SummaryEvent::ProviderError(None)], Ok(()));
    assert_eq!(
        generate_summary(&mut silent, &one(), "id").unwrap_err(),
        "delegated compaction summary provider error"
    );
    let mut empty = Fixed(vec![SummaryEvent::Text("  ".to_string())], Ok(()));
    assert_eq!(
        generate_summary(&mut empty, &one(), "id").unwrap_err(),
        "delegated compaction summary produced empty output"
    );
    let mut none = Fixed(vec![], Ok(()));
    assert_eq!(
        generate_summary(&mut none, &[], "id").unwrap_err(),
        "delegated compaction summary unavailable"
    );
    let mut fine = Fixed(vec![SummaryEvent::Text(" ok ".to_string())], Ok(()));
    assert_eq!(generate_summary(&mut fine, &one(), "id").unwrap(), "ok");
}
