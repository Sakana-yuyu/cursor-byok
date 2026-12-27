//! What a conversation's history replays as, against Go's
//! `HistoryProjector.ProjectPromptReplay`.

use cursor_backend::history::{ConversationFile, HistoryEntry};
use cursor_backend::model::types::Message;
use cursor_backend::replay_projection::project_prompt_replay;
use serde_json::Value;

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

fn entry(row: &Value) -> HistoryEntry {
    let payload = text(&row["payload"]);
    HistoryEntry {
        seq: row["seq"].as_i64().unwrap_or(0),
        turn_seq: row["turn_seq"].as_i64().unwrap_or(0),
        request_id: text(&row["request_id"]),
        role: text(&row["role"]),
        kind: text(&row["kind"]),
        tool_call_id: text(&row["tool_call_id"]),
        payload: (!payload.is_empty())
            .then(|| serde_json::value::RawValue::from_string(payload).unwrap()),
        ..HistoryEntry::default()
    }
}

#[test]
fn replay_matches_go() {
    let golden = include_str!("golden/replay_projection.jsonl");
    let mut checked = 0;
    let mut failures = Vec::new();
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let id = text(&row["id"]);
        // A payload that is not JSON cannot be held by the history at all.
        let storable = row["entries"].as_array().unwrap().iter().all(|entry| {
            let payload = text(&entry["payload"]);
            payload.is_empty() || serde_json::from_str::<Value>(&payload).is_ok()
        });
        if !storable {
            continue;
        }
        let conversation = ConversationFile {
            entries: row["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(entry)
                .collect(),
            next_turn_seq: row["next_turn_seq"].as_i64().unwrap(),
            ..ConversationFile::default()
        };
        let ours = project_prompt_replay(&conversation, &text(&row["today"]));
        if row.get("error").is_some() {
            if ours.is_ok() {
                failures.push(format!("{id}: Go failed, we did not"));
            }
            checked += 1;
            continue;
        }
        let expected: Vec<Message> = serde_json::from_value(row["out"].clone()).unwrap();
        match ours {
            Err(error) => failures.push(format!("{id}: we failed: {error}")),
            Ok(ours) if ours != expected => {
                let at = ours
                    .iter()
                    .zip(&expected)
                    .position(|(a, b)| a != b)
                    .unwrap_or(ours.len().min(expected.len()));
                failures.push(format!(
                    "{id}: differs at {at} (ours {} messages, Go {}): ours {:?} Go {:?}",
                    ours.len(),
                    expected.len(),
                    ours.get(at),
                    expected.get(at)
                ));
            }
            Ok(_) => {}
        }
        checked += 1;
    }
    assert!(checked > 400, "{checked} rows");
    assert!(
        failures.is_empty(),
        "{} of {checked} differ:\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
