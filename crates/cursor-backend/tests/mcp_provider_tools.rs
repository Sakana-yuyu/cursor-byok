//! Replays recorded MCP provider-tool scenarios and compares them with Go.

use cursor_backend::bridge::ToolInvocation;
use cursor_backend::mcp_provider_tools::*;
use cursor_proto::agent::v1::McpToolDefinition;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/mcp_provider_tools.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {n}");
        let defs: Vec<McpToolDefinition> = row["defs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| cursor_proto::from_json(d.clone()).unwrap())
            .collect();
        // The conversation keeps one definition per name; the recorder's
        // conversation did the same, so reduce the same way here.
        let mut order: Vec<String> = Vec::new();
        let mut by_name: std::collections::BTreeMap<String, McpToolDefinition> = Default::default();
        for d in &defs {
            let name = d.name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            if !by_name.contains_key(&name) {
                order.push(name.clone());
            }
            by_name.insert(name, d.clone());
        }
        let definitions: Vec<McpToolDefinition> =
            order.iter().map(|name| by_name[name].clone()).collect();
        let base = strings(&row["base"]);
        match append_tools(&base, &definitions) {
            Ok((out, added)) => {
                assert!(!row["err"].as_bool().unwrap(), "{at}");
                assert_eq!(out, strings(&row["out"]), "{at}");
                assert_eq!(added as u64, row["added"].as_u64().unwrap(), "{at}");
            }
            Err(_) => assert!(row["err"].as_bool().unwrap(), "{at}"),
        }
        let set: Vec<String> = tool_name_set(&definitions).into_iter().collect();
        assert_eq!(set, strings(&row["set"]), "{at}");
        for want in row["rewrites"].as_array().into_iter().flatten() {
            let invocation = ToolInvocation {
                call_id: "c1".into(),
                name: s(&want["name"]),
                arguments: s(&want["args"]),
            };
            let here = format!("{at} {} {}", s(&want["name"]), s(&want["args"]));
            match rewrite_invocation(&definitions, invocation) {
                Ok((out, ok)) => {
                    assert!(!want["err"].as_bool().unwrap(), "{here}");
                    assert_eq!(ok, want["ok"].as_bool().unwrap(), "{here}");
                    assert_eq!(out.name, s(&want["out_name"]), "{here}");
                    assert_eq!(out.arguments, s(&want["out_args"]), "{here}");
                }
                Err(_) => assert!(want["err"].as_bool().unwrap(), "{here}"),
            }
        }
    }
}
