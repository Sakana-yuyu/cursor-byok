//! Replays recorded prompt breakdowns and compares them with Go.

use cursor_backend::model::types::Message;
use cursor_backend::token_breakdown::*;
use serde_json::{Value, json};

#[test]
fn matches_go() {
    let text = include_str!("golden/token_breakdown.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if let Some(value) = row.get("clamp") {
            let got = clamp_to_i32(value.as_i64().unwrap());
            assert_eq!(json!(got), row["out"], "{line}");
            continue;
        }
        let messages: Vec<Message> =
            serde_json::from_value(row["msgs"].clone()).unwrap_or_default();
        let tools: Vec<String> = row["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| t.as_str().unwrap().to_string())
            .collect();
        let has = row["has"].as_bool().unwrap();
        let used = row["used"].as_u64().unwrap() as u32;
        let max = row["max"].as_u64().unwrap() as u32;
        let got = checkpoint_breakdown(has.then_some((&messages[..], &tools[..])), used, max);
        let got = match got {
            None => Value::Null,
            Some(snap) => json!({
                "total": snap.total_used_tokens,
                "max": snap.max_tokens,
                "cats": snap.categories.iter().map(|c| json!([c.id, c.label, c.estimated_tokens])).collect::<Vec<_>>(),
            }),
        };
        // Go writes no categories as `null`.
        let mut got = got;
        if got["cats"] == json!([]) {
            got["cats"] = Value::Null;
        }
        assert_eq!(got, row["out"], "{line}");
    }
    assert!(rows > 400);
}

#[test]
fn summary_markers() {
    let mut m = Message::default();
    assert!(!is_conversation_summary_message(&m));
    m.content = "x </conversation_summary>".into();
    assert!(is_conversation_summary_message(&m));
}
