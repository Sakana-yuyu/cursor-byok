//! Replays recorded MCP failures and compares the cleaned text with Go.

use cursor_backend::mcp_error::sanitize_runtime_error;
use cursor_backend::mcp_scanner::McpServerConfig;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn list(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/mcp_error.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let mut config = McpServerConfig {
            url: s(&row["url"]),
            args: list(&row["args"]),
            ..Default::default()
        };
        // Keys do not matter, only the values.
        for (i, v) in list(&row["env"]).into_iter().enumerate() {
            config.env.insert(format!("e{i}"), v);
        }
        for (i, v) in list(&row["headers"]).into_iter().enumerate() {
            config.headers.insert(format!("h{i}"), v);
        }
        assert_eq!(
            sanitize_runtime_error(&s(&row["msg"]), &config),
            s(&row["out"]),
            "{line}"
        );
    }
    assert!(rows > 400, "{rows}");
}
