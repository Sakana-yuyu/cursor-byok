//! Replays recorded turn summaries and compares them with Go.

use cursor_backend::history::{ConversationFile, Timestamp};
use cursor_backend::runtime_summary::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn stamp(value: &Value) -> Timestamp {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/runtime_summary.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if s(&row["kind"]) == "trunc" {
            assert_eq!(
                truncate_runes(&s(&row["in"]), row["n"].as_u64().unwrap() as usize),
                s(&row["out"]),
                "{line}"
            );
            continue;
        }
        let mut conv: ConversationFile = serde_json::from_value(row["conv"].clone()).unwrap();
        // The entries are stored apart, so they are read on their own.
        // (Read from the line itself: a repeated name in a payload must survive.)
        #[derive(serde::Deserialize)]
        struct Raw {
            conv: Stored,
        }
        #[derive(serde::Deserialize, Default)]
        struct Stored {
            #[serde(default)]
            entries: Vec<cursor_backend::history::HistoryEntry>,
        }
        conv.entries = serde_json::from_str::<Raw>(line).unwrap().conv.entries;
        let (req, mc) = (s(&row["req"]), s(&row["mc"]));
        assert_eq!(
            build_turn_summary_text(&s(&row["user"]), &s(&row["acc"]), Some(&conv)),
            s(&row["text"]),
            "{line}"
        );
        let model_id = row["stream"]["model_id"].as_str().unwrap_or("").to_string();
        let info = row.get("stream").map(|stream| StreamInfo {
            model_id: &model_id,
            turn_seq: stream["turn_seq"].as_i64().unwrap(),
            created_at: stamp(&stream["created_at"]),
        });
        let outcome = build_summary_turn_outcome(info.as_ref(), &conv, &req, &mc);
        assert_eq!(Value::Object(outcome), row["outcome"], "{line}");
        let annotations = build_summary_annotations(Some(&conv), &req).map(Value::Object);
        assert_eq!(annotations.as_ref(), row.get("annotations"), "{line}");
        let sel: Vec<String> = row["sel"].as_array().unwrap().iter().map(s).collect();
        let sel: Vec<&str> = sel.iter().map(String::as_str).collect();
        assert_eq!(
            filter_entries_by_kind(&conv.entries, &sel).len() as u64,
            row["filtered"].as_u64().unwrap(),
            "{line}"
        );
    }
    assert_eq!(rows, 1507);
}
