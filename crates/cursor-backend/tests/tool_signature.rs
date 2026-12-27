//! What a tool call is called, against what Go called it.

use cursor_backend::tool_signature::{normalize_value, signature};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[test]
fn signatures_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/tool_signature.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "sig" => assert_eq!(
                signature(text(&row["name"]), text(&row["args"])),
                text(&row["out"]),
                "{row}"
            ),
            "value" => assert_eq!(
                normalize_value(text(&row["in"])),
                text(&row["out"]),
                "{row}"
            ),
            other => panic!("unknown op {other}"),
        }
    }
    assert_eq!(rows, 388);
}
