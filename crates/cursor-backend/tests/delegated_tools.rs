//! Which tools a delegated worker gets, against what Go decided.

use std::collections::{HashMap, HashSet};

use cursor_backend::delegated_tools::{
    Invocation, assistant_tool_message, descriptor_name, filter_tools, needs_cursor_interaction,
    normalize_ids, refusal, tool_allowed,
};
use serde_json::{Value, json};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn tool_set(index: u64) -> Vec<&'static str> {
    match index {
        0 => vec![
            "Read",
            "Grep",
            "Task",
            "Shell",
            "AwaitShell",
            "WriteShellStdin",
            "ForceBackgroundShell",
            "ForceBackgroundSubagent",
            "UpdateCurrentStep",
            "Glob",
            "mcp_a",
            "mcp_b",
            " Read ",
            "Edit",
        ],
        1 => vec!["Read"],
        2 => vec!["Task", "Shell"],
        _ => vec![],
    }
}

fn permissions(index: u64) -> HashMap<String, bool> {
    let pairs: Vec<(&str, bool)> = match index {
        0 | 1 => vec![],
        2 => vec![("Read", true)],
        3 => vec![("Read", false)],
        4 => vec![("Grep", false), ("CallMcpTool", true)],
        5 => vec![("CallMcpTool", false)],
        6 => vec![(" Read ", false)],
        _ => vec![("Edit", true), ("Read", true), ("Glob", false)],
    };
    pairs
        .into_iter()
        .map(|(name, allowed)| (name.to_string(), allowed))
        .collect()
}

fn mcp(index: u64) -> HashSet<String> {
    match index {
        0 => HashSet::new(),
        1 => ["mcp_a".to_string()].into(),
        _ => ["mcp_a".to_string(), "mcp_b".to_string()].into(),
    }
}

fn whitelist(index: u64) -> Vec<String> {
    let items: &[&str] = match index {
        0 | 1 => &[],
        2 => &["Read", "Grep"],
        3 => &[" Read ", "Task", "Shell"],
        4 => &["mcp_a", "Glob"],
        _ => &["nothing"],
    };
    items.iter().map(|item| item.to_string()).collect()
}

fn descriptor(name: &str) -> String {
    json!({"type": "function", "function": {"name": name}}).to_string()
}

fn invocation_sets() -> Vec<Vec<Invocation>> {
    let plain = |id: &str, name: &str| Invocation {
        call_id: id.to_string(),
        tool_name: name.to_string(),
        ..Invocation::default()
    };
    vec![
        vec![],
        vec![Invocation {
            args_json: "{\"p\":1}".to_string(),
            ..plain(" a ", " Read ")
        }],
        vec![
            Invocation {
                reasoning_content: " think ".into(),
                reasoning_signature: " sig ".into(),
                reasoning_signature_source: " src ".into(),
                reasoning_provider_item_id: " rid ".into(),
                reasoning_provider_status: " st ".into(),
                reasoning_provider_summary: json!([{"t": "x"}]),
                provider_item_id: " pi ".into(),
                provider_call_id: " pc ".into(),
                provider_status: " ps ".into(),
                ..plain("a", "Read")
            },
            Invocation {
                reasoning_content: "ignored".into(),
                provider_item_id: "pi2".into(),
                ..plain("b", "Grep")
            },
        ],
        vec![plain("", "X"), plain("  ", "Y")],
    ]
}

#[test]
fn delegated_tools_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/delegated_tools.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "name" => match descriptor_name(text(&row["in"])) {
                Ok(name) => {
                    assert!(row["err"].is_null(), "{row}");
                    assert_eq!(name, text(&row["name"]), "{row}");
                }
                Err(message) => {
                    let want = text(&row["err"]);
                    if want.contains("invalid character") || want.contains("after ") {
                        assert!(
                            message.starts_with("decode tool descriptor failed: "),
                            "{row}"
                        );
                    } else {
                        assert_eq!(message, want, "{row}");
                    }
                }
            },
            "filter" => {
                let tools: Vec<String> = tool_set(row["set"].as_u64().unwrap())
                    .into_iter()
                    .map(descriptor)
                    .collect();
                let got = filter_tools(
                    &tools,
                    &permissions(row["perm"].as_u64().unwrap()),
                    &mcp(row["mcp"].as_u64().unwrap()),
                    &whitelist(row["white"].as_u64().unwrap()),
                )
                .unwrap();
                let names: Vec<String> = got
                    .iter()
                    .map(|raw| descriptor_name(raw).unwrap())
                    .collect();
                let want: Vec<String> = row["names"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| text(n).to_string())
                    .collect();
                assert_eq!(names, want, "{row}");
            }
            "filter_bad" => {
                let cases: [&[&str]; 3] = [
                    &["{\"function\":{\"name\":\"Read\"}}", "{\"function\":{}}"],
                    &["{"],
                    &["{\"function\":{\"name\":\"Read\"}}", "[]", "null"],
                ];
                let tools: Vec<String> = cases[row["case"].as_u64().unwrap() as usize]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let got = filter_tools(&tools, &HashMap::new(), &HashSet::new(), &[]);
                match got {
                    Ok(list) => {
                        assert!(row["err"].is_null(), "{row}");
                        assert_eq!(list.len() as u64, row["n"].as_u64().unwrap(), "{row}");
                    }
                    Err(message) => assert!(!row["err"].is_null() && !message.is_empty(), "{row}"),
                }
            }
            "interaction" => assert_eq!(
                needs_cursor_interaction(text(&row["in"])),
                row["out"] == true,
                "{row}"
            ),
            "allowed" => assert_eq!(
                tool_allowed(
                    &permissions(row["perm"].as_u64().unwrap()),
                    text(&row["in"])
                ),
                row["out"] == true,
                "{row}"
            ),
            "assistant" => {
                let set = &invocation_sets()[row["case"].as_u64().unwrap() as usize];
                let message = assistant_tool_message(text(&row["text"]), set);
                assert_eq!(message.role, text(&row["role"]), "{row}");
                assert_eq!(message.content, text(&row["content"]), "{row}");
                assert_eq!(message.reasoning_content, text(&row["reason"]), "{row}");
                assert_eq!(message.reasoning_signature, text(&row["sig"]), "{row}");
                assert_eq!(
                    message.reasoning_signature_source,
                    text(&row["src"]),
                    "{row}"
                );
                assert_eq!(
                    message.openai_responses_reasoning_id,
                    text(&row["rid"]),
                    "{row}"
                );
                assert_eq!(
                    message.openai_responses_reasoning_status,
                    text(&row["rst"]),
                    "{row}"
                );
                let summary = text(&row["rsum"]);
                let want: Value = if summary.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_str(summary).unwrap()
                };
                assert_eq!(message.openai_responses_reasoning_summary, want, "{row}");
                let calls = row["calls"].as_array().cloned().unwrap_or_default();
                assert_eq!(message.tool_calls.len(), calls.len(), "{row}");
                for (got, want) in message.tool_calls.iter().zip(&calls) {
                    assert_eq!(got.id, text(&want["id"]), "{row}");
                    assert_eq!(got.call_type, text(&want["type"]), "{row}");
                    assert_eq!(got.function.name, text(&want["name"]), "{row}");
                    assert_eq!(got.function.arguments, text(&want["args"]), "{row}");
                    assert_eq!(got.openai_responses_id, text(&want["rid"]), "{row}");
                    assert_eq!(got.openai_responses_call_id, text(&want["rcall"]), "{row}");
                    assert_eq!(got.openai_responses_status, text(&want["rstatus"]), "{row}");
                }
            }
            "ids" => {
                let mut list: Vec<Invocation> = row["in"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| Invocation {
                        call_id: text(id).to_string(),
                        ..Invocation::default()
                    })
                    .collect();
                normalize_ids(&mut list);
                let got: Vec<&str> = list.iter().map(|i| i.call_id.as_str()).collect();
                let want: Vec<&str> = row["out"].as_array().unwrap().iter().map(text).collect();
                assert_eq!(got, want, "{row}");
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(rows > 700, "only {rows} rows");
}

#[test]
fn a_nested_or_terminal_call_is_refused_before_routing() {
    assert!(refusal(" Task ").unwrap().contains("Task"));
    assert!(refusal("Shell").unwrap().contains("Shell"));
    assert!(refusal("UpdateCurrentStep").unwrap().contains("Shell"));
    assert_eq!(refusal("Read"), None);
}
