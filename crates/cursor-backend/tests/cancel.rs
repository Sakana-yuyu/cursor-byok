//! What cancelling a turn says and does, against what Go recorded for the
//! reason handling and the entries it writes.

use std::sync::{Arc, Mutex};

use cursor_backend::broker::{Broker, Opening};
use cursor_backend::cancel::{
    ExecCancel, ExecView, control_entry, entry_reason, first_non_empty, is_backgrounded,
    is_delegation_kind, is_follow_up_reason, plan_exec_cancels, replay_policy, terminal_message,
};
use serde_json::{Value, json};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn entry_json(entry: &cursor_backend::history::HistoryEntry, with_turn: bool) -> Value {
    let mut out = json!({
        "kind": entry.kind,
        "payload": entry.payload.as_ref().map(|p| p.get()).unwrap_or(""),
        "request": entry.request_id,
        "role": entry.role,
    });
    if with_turn {
        out["turn"] = entry.turn_seq.into();
    }
    out
}

#[test]
fn cancel_decisions_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/cancel.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("reason").is_some() {
            let reason = text(&row["reason"]);
            assert_eq!(is_follow_up_reason(reason), row["followUp"], "{row}");
            assert_eq!(replay_policy(reason), text(&row["policy"]), "{row}");
            assert_eq!(entry_reason(reason), text(&row["entryReason"]), "{row}");
            assert_eq!(terminal_message(reason), text(&row["terminal"]), "{row}");
            let canceled = control_entry(7, " r1 ", reason, false);
            assert_eq!(entry_json(&canceled, true), row["canceled"], "{row}");
            let interrupted = control_entry(0, "r1", reason, true);
            assert_eq!(entry_json(&interrupted, false), row["interrupted"], "{row}");
        } else if row.get("state").is_some() {
            assert_eq!(is_backgrounded(text(&row["state"])), row["backgrounded"]);
        } else {
            assert_eq!(is_delegation_kind(text(&row["kind"])), row["delegation"]);
        }
    }
    assert_eq!(rows, 25);
}

#[test]
fn the_first_text_that_is_not_blank_wins() {
    assert_eq!(first_non_empty(["", "  ", " a ", "b"]), "a");
    assert_eq!(first_non_empty(["", "\t"]), "");
}

#[test]
fn a_cancel_calls_off_what_the_client_is_running() {
    let execs = [
        ExecView {
            exec_id: "e1",
            kind: "shell",
            stream_state: "",
        },
        ExecView {
            exec_id: "e2",
            kind: " subagent ",
            stream_state: "open",
        },
        ExecView {
            exec_id: "e3",
            kind: "delegation_aggregate",
            stream_state: "",
        },
        ExecView {
            exec_id: "e4",
            kind: "shell",
            stream_state: " backgrounded ",
        },
        ExecView {
            exec_id: "e5",
            kind: "subagent",
            stream_state: "backgrounded",
        },
    ];
    assert_eq!(
        plan_exec_cancels(&execs),
        [
            ExecCancel {
                exec_id: "e1".into(),
                cancel_subagent: false,
                abort: true
            },
            ExecCancel {
                exec_id: "e2".into(),
                cancel_subagent: true,
                abort: true
            },
        ]
    );
}

#[test]
fn stopping_the_provider_calls_it_off_and_retires_what_it_still_says() {
    let broker = Broker::new();
    broker.open(Opening::new("r1")).unwrap();
    let log = Arc::new(Mutex::new(0));
    let called = Arc::clone(&log);
    broker.with("r1", |stream| {
        stream.provider_active = true;
        stream.provider_cancel = Some(Box::new(move || *called.lock().unwrap() += 1));
    });
    assert!(broker.stop_provider(" r1 "));
    assert!(broker.stop_provider("r1"));
    assert_eq!(*log.lock().unwrap(), 1);
    broker.with("r1", |stream| {
        assert!(!stream.provider_active && stream.provider_cancel.is_none());
        assert_eq!((stream.provider_token, stream.compaction_token), (2, 2));
    });
    assert!(!broker.stop_provider("nobody"));
}

#[test]
fn only_a_newer_request_makes_a_replay_drop_the_turn() {
    assert_eq!(
        replay_policy("Superseded by newer request"),
        "drop_unstarted_turn"
    );
    assert_eq!(replay_policy("superseded by another"), "keep_stable_input");
    assert_eq!(replay_policy("newer request"), "keep_stable_input");
}
