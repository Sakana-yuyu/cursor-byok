//! Replays recorded turns and compares the verdicts with Go.

use cursor_backend::history::HistoryEntry;
use cursor_backend::projection_chain::validate_turn_tool_chain;
use serde_json::{Value, value::RawValue};

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/projection_chain.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let entries: Vec<HistoryEntry> = row["entries"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|e| {
                let payload = s(&e["payload"]);
                HistoryEntry {
                    kind: s(&e["kind"]),
                    request_id: s(&e["req"]),
                    tool_call_id: s(&e["id"]),
                    payload: (!payload.is_empty())
                        .then(|| RawValue::from_string(payload).ok())
                        .flatten(),
                    ..Default::default()
                }
            })
            .collect();
        let mut got = validate_turn_tool_chain(&entries);
        // Go names any one of the incomplete calls.
        if got.starts_with("incomplete tool chain") {
            got = "incomplete tool chain".into();
        }
        assert_eq!(got, s(&row["out"]), "{line}");
    }
    assert_eq!(rows, 1500);
}
