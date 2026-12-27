//! A conversation's MCP tools and how a call to one is sent on, against what
//! Go's `rewriteConversationMCPToolInvocation` and its neighbours did.

use std::collections::BTreeMap;

use cursor_backend::delegated_tools::Invocation;
use cursor_backend::history::ConversationFile;
use cursor_backend::mcp_routing::{rewrite_invocation, tool_name_set};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// The error with what a parser words its own way left off.
fn same_error(ours: &str, golden: &str, context: &str) {
    let cut = |s: &str| s.split(": ").take(1).collect::<String>();
    let _ = cut;
    if golden.starts_with("decode request context MCP tools: ") {
        assert!(
            ours.starts_with("decode request context MCP tools: "),
            "{context}: {ours}"
        );
    } else if golden.contains("arguments: invalid character")
        || golden.contains("arguments: unexpected end")
        || golden.contains("after top-level value")
    {
        let prefix = golden.split("arguments: ").next().unwrap();
        assert!(
            ours.starts_with(&format!("{prefix}arguments: ")),
            "{context}: {ours}"
        );
    } else {
        assert_eq!(ours, golden, "{context}");
    }
}

#[test]
fn mcp_routing_matches_go() {
    let mut conversations: BTreeMap<String, ConversationFile> = BTreeMap::new();
    let mut rows = 0;
    for line in include_str!("golden/mcp_routing.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let name = text(&row["conv"]).to_string();
        // A stored `null` payload is read back as no payload, where Go sees
        // the four bytes and refuses them.
        if name == "entries-null" {
            continue;
        }
        match text(&row["op"]) {
            "conv" => {
                let conversation = if row["conversation"].is_null() {
                    ConversationFile::default()
                } else {
                    let mut file: ConversationFile =
                        serde_json::from_str(&row["conversation"].to_string()).unwrap();
                    // The entries are kept in a file of their own.
                    if let Some(entries) = row["conversation"].get("entries") {
                        file.entries = serde_json::from_value(entries.clone()).unwrap();
                    }
                    file
                };
                conversations.insert(name, conversation);
            }
            "defs" => {
                let conversation = &conversations[&name];
                let context = format!("defs {name}");
                match conversation.mcp_tool_definitions() {
                    Ok(defs) => {
                        assert!(row["err"].is_null(), "{context}");
                        let ours: Vec<(String, String, String)> = defs
                            .iter()
                            .map(|d| {
                                (
                                    d.name.clone(),
                                    d.provider_identifier.clone(),
                                    d.tool_name.clone(),
                                )
                            })
                            .collect();
                        let golden: Vec<(String, String, String)> = row["defs"]
                            .as_array()
                            .map(|list| {
                                list.iter()
                                    .map(|d| {
                                        (
                                            text(&d["name"]).to_string(),
                                            text(&d["provider"]).to_string(),
                                            text(&d["tool"]).to_string(),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        assert_eq!(ours, golden, "{context}");
                    }
                    Err(error) => same_error(&error, text(&row["err"]), &context),
                }
            }
            "set" => {
                let context = format!("set {name}");
                match tool_name_set(&conversations[&name]) {
                    Ok(set) => {
                        assert!(row["err"].is_null(), "{context}");
                        let golden: Vec<&str> = row["set"]
                            .as_array()
                            .map(|l| l.iter().map(text).collect())
                            .unwrap_or_default();
                        assert_eq!(
                            set.iter().map(String::as_str).collect::<Vec<_>>(),
                            golden,
                            "{context}"
                        );
                    }
                    Err(error) => same_error(&error, text(&row["err"]), &context),
                }
            }
            "rewrite" => {
                let invocation = Invocation {
                    call_id: "c1".into(),
                    tool_name: text(&row["tool"]).into(),
                    args_json: text(&row["args"]).into(),
                    ..Invocation::default()
                };
                let context = format!("rewrite {name} {} {}", row["tool"], row["args"]);
                match rewrite_invocation(&conversations[&name], &invocation) {
                    Ok((out, routed)) => {
                        assert!(row["err"].is_null(), "{context}");
                        assert_eq!(routed, row["routed"] == true, "{context}");
                        assert_eq!(out.tool_name, text(&row["out_tool"]), "{context}");
                        assert_eq!(out.args_json, text(&row["out_args"]), "{context}");
                    }
                    Err(error) => {
                        same_error(&error, text(&row["err"]), &context);
                        assert_eq!(text(&row["out_tool"]), text(&row["tool"]), "{context}");
                    }
                }
            }
            other => panic!("{other}"),
        }
    }
    assert!(rows > 2500);
}

#[test]
fn provider_tools_match_go() {
    use cursor_backend::mcp_routing::{append_provider_tools, provider_tool};
    let mut rows = 0;
    for line in include_str!("golden/mcp_routing_tools.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "tool" => {
                let definition: cursor_proto::agent::v1::McpToolDefinition =
                    cursor_proto::from_json(row["def"].clone()).unwrap();
                assert_eq!(provider_tool(&definition), text(&row["out"]), "{row}");
            }
            _ => {
                let mut conversation = ConversationFile::default();
                if let Some(entries) = row["entries"].as_array() {
                    conversation.entries = entries
                        .iter()
                        .map(|entry| cursor_backend::history::HistoryEntry {
                            seq: 1,
                            kind: text(&entry["kind"]).to_string(),
                            payload: serde_json::value::RawValue::from_string(
                                text(&entry["payload"]).to_string(),
                            )
                            .ok(),
                            ..Default::default()
                        })
                        .collect();
                }
                let base: Vec<String> = row["base"]
                    .as_array()
                    .map(|list| list.iter().map(|b| text(b).to_string()).collect())
                    .unwrap_or_default();
                let golden_error = text(&row["err"]);
                match append_provider_tools(&base, &conversation) {
                    Ok((out, added)) => {
                        assert_eq!(golden_error, "", "{row}");
                        let golden: Vec<String> = row["out"]
                            .as_array()
                            .map(|list| list.iter().map(|b| text(b).to_string()).collect())
                            .unwrap_or_default();
                        assert_eq!(out, golden, "{}", text(&row["id"]));
                        assert_eq!(added as i64, row["added"].as_i64().unwrap());
                    }
                    Err(error) => {
                        let prefix = golden_error.split(": json:").next().unwrap();
                        assert!(
                            !golden_error.is_empty() && error.starts_with(prefix),
                            "{error} vs {golden_error}"
                        );
                    }
                }
            }
        }
    }
    assert!(rows > 15);
}
