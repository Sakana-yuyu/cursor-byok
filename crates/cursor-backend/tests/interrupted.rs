//! Replays recorded interrupted marks and compares them with Go.

use cursor_backend::history::{ConversationFile, HistoryEntry, Timestamp};
use cursor_backend::interrupted::*;
use serde_json::{Value, json, value::RawValue};
use time::{Duration, OffsetDateTime};

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/interrupted.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "stale" => {
                assert_eq!(
                    json!(loop_status_is_stale(&s(&row["status"]))),
                    row["out"],
                    "{line}"
                )
            }
            "new" => {
                let entry = new_interrupted_entry(
                    row["turn"].as_i64().unwrap(),
                    &s(&row["req"]),
                    &s(&row["reason"]),
                );
                let want = &row["entry"];
                assert_eq!(json!(entry.turn_seq), want["turn"], "{line}");
                assert_eq!(json!(entry.request_id), want["req"], "{line}");
                assert_eq!(json!(entry.role), want["role"], "{line}");
                assert_eq!(json!(entry.kind), want["kind"], "{line}");
                assert_eq!(entry.payload.unwrap().get(), s(&want["payload"]), "{line}");
            }
            _ => {
                let payload = s(&row["payload"]);
                let entry = HistoryEntry {
                    kind: s(&row["ekind"]),
                    payload: (!payload.is_empty())
                        .then(|| RawValue::from_string(payload).ok())
                        .flatten(),
                    ..Default::default()
                };
                let got = interrupted_entry_reason(&entry);
                assert_eq!(got.is_some(), row["ok"].as_bool().unwrap(), "{line}");
                assert_eq!(got.unwrap_or_default(), s(&row["reason"]), "{line}");
            }
        }
    }
    assert!(rows > 100);
}

fn at(seconds: i64) -> Timestamp {
    Timestamp(OffsetDateTime::UNIX_EPOCH + Duration::seconds(seconds))
}

fn conversation(status: &str, request: &str, updated: i64) -> ConversationFile {
    ConversationFile {
        current_loop_status: status.into(),
        current_request_id: request.into(),
        current_turn_seq: 4,
        updated_at: at(updated),
        ..Default::default()
    }
}

#[test]
fn a_stale_conversation_gets_a_mark() {
    let started = at(1000);
    let entries = interrupt_entries(&conversation("running", " r1 ", 10), true, started, "why");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].turn_seq, 4);
    assert_eq!(entries[0].request_id, "r1");
    assert_eq!(
        interrupted_entry_reason(&entries[0]).as_deref(),
        Some("why")
    );
}

#[test]
fn restart_pass_leaves_conversations_touched_since_start() {
    let started = at(1000);
    for updated in [1000, 1001] {
        let c = conversation("running", "r1", updated);
        assert!(interrupt_entries(&c, true, started, "x").is_empty());
        // At run time the same conversation is marked.
        assert_eq!(interrupt_entries(&c, false, started, "x").len(), 1);
        assert!(!stale_needs_interrupt(&c, started, |_| false));
    }
}

#[test]
fn other_conversations_are_left_alone() {
    let started = at(1000);
    assert!(interrupt_entries(&conversation("idle", "r1", 1), true, started, "x").is_empty());
    assert!(interrupt_entries(&conversation("running", "  ", 1), false, started, "x").is_empty());
    let c = conversation("waiting_tool", "r1", 1);
    assert!(stale_needs_interrupt(&c, started, |_| false));
    assert!(!stale_needs_interrupt(&c, started, |id| id == "r1"));
    assert!(!stale_needs_interrupt(
        &conversation("running", " ", 1),
        started,
        |_| false
    ));
    assert!(!stale_needs_interrupt(
        &conversation("done", "r1", 1),
        started,
        |_| false
    ));
}
