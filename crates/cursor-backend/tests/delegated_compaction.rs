//! A delegated worker's message budget, against what Go decided.

use std::collections::HashMap;

use cursor_backend::delegated_compaction::{
    Stats, budget_for_window, cut_index, drop_early, estimate_messages, estimate_text, group,
    is_context_overflow, is_safe_cut_boundary, maybe_compact, omitted_text,
    snip_oversized_tool_results, window,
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

fn stats_json(stats: &Stats) -> Value {
    serde_json::json!({
        "snip": stats.snipped,
        "dropped": stats.dropped,
        "before": stats.before_tokens,
        "after": stats.after_tokens,
        "bg": stats.before_groups,
        "ag": stats.after_groups,
    })
}

#[test]
fn delegated_compaction_matches_go() {
    let rows: Vec<Value> = include_str!("golden/delegated_compaction.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut scenarios: HashMap<String, Value> = HashMap::new();
    for row in &rows {
        if row["op"] == "estimate" {
            scenarios.insert(text(&row["name"]).to_string(), row["specs"].clone());
        }
    }
    let messages = |row: &Value| build(&scenarios[text(&row["name"])]);
    for row in &rows {
        match text(&row["op"]) {
            "budget" => assert_eq!(
                budget_for_window(row["window"].as_i64().unwrap()),
                row["out"].as_i64().unwrap(),
                "{row}"
            ),
            "overflow" => assert_eq!(
                is_context_overflow(text(&row["in"])),
                row["out"] == true,
                "{row}"
            ),
            "omitted" => assert_eq!(omitted_text(text(&row["in"])), text(&row["out"]), "{row}"),
            "text" => assert_eq!(
                estimate_text(text(&row["in"])),
                row["out"].as_i64().unwrap(),
                "{row}"
            ),
            "estimate" => assert_eq!(
                estimate_messages(&build(&row["specs"])),
                row["out"].as_i64().unwrap(),
                "{row}"
            ),
            "groups" => match group(&messages(row)) {
                Ok(groups) => {
                    assert!(row["err"].is_null(), "{row}");
                    let want = row["groups"].as_array().unwrap();
                    assert_eq!(groups.len(), want.len(), "{row}");
                    for (got, want) in groups.iter().zip(want) {
                        assert_eq!(got.start as u64, want["s"].as_u64().unwrap(), "{row}");
                        assert_eq!(got.end as u64, want["e"].as_u64().unwrap(), "{row}");
                        assert_eq!(got.protected, want["p"] == true, "{row}");
                        assert_eq!(got.has_tools, want["t"] == true, "{row}");
                    }
                }
                Err(message) => assert_eq!(message, text(&row["err"]), "{row}"),
            },
            "safe" => {
                let msgs = messages(row);
                let index = row["index"].as_i64().unwrap();
                let got = usize::try_from(index).is_ok_and(|i| is_safe_cut_boundary(&msgs, i));
                assert_eq!(got, row["out"] == true, "{row}");
            }
            "cut" => assert_eq!(
                cut_index(&messages(row), row["keep"].as_i64().unwrap()).map(|i| i as i64),
                row["out"].as_i64().filter(|v| *v >= 0),
                "{row}"
            ),
            "window" => {
                let mut stats = Stats::default();
                let result = window(
                    &messages(row),
                    row["budget"].as_i64().unwrap(),
                    Some(&mut stats),
                );
                match result {
                    Ok((out, changed)) => {
                        assert!(row["err"].is_null(), "{row}");
                        assert_eq!(project(&out), row["out"], "{row}");
                        assert_eq!(changed, row["changed"] == true, "{row}");
                        assert_eq!(stats_json(&stats), row["stats"], "{row}");
                    }
                    Err(message) => {
                        assert_eq!(message, text(&row["err"]), "{row}");
                        assert_eq!(stats_json(&stats), row["stats"], "{row}");
                    }
                }
            }
            "maybe" => {
                let mut stats = Stats::default();
                let (out, changed) = maybe_compact(
                    messages(row),
                    row["budget"].as_i64().unwrap(),
                    Some(&mut stats),
                );
                assert_eq!(project(&out), row["out"], "{row}");
                assert_eq!(changed, row["changed"] == true, "{row}");
                assert_eq!(stats_json(&stats), row["stats"], "{row}");
            }
            "snip" => {
                let mut stats = Stats::default();
                let mut msgs = messages(row);
                let changed = snip_oversized_tool_results(
                    &mut msgs,
                    row["budget"].as_i64().unwrap(),
                    Some(&mut stats),
                );
                assert_eq!(project(&msgs), row["out"], "{row}");
                assert_eq!(changed, row["changed"] == true, "{row}");
                assert_eq!(stats_json(&stats), row["stats"], "{row}");
            }
            "drop" => {
                let mut stats = Stats::default();
                let (out, changed) = drop_early(
                    messages(row),
                    row["budget"].as_i64().unwrap(),
                    Some(&mut stats),
                );
                assert_eq!(project(&out), row["out"], "{row}");
                assert_eq!(changed, row["changed"] == true, "{row}");
                assert_eq!(stats_json(&stats), row["stats"], "{row}");
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(rows.len() > 3300, "only {} rows", rows.len());
}
