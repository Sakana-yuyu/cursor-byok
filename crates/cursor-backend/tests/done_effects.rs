use cursor_backend::done::{DoneFacts, done_plan};
use cursor_backend::done_driver::{Handled, carry_out};
use cursor_backend::done_effects::*;
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::turn::PendingCompletion;
use cursor_proto::agent::v1::AgentMode;

fn store(name: &str) -> ConversationFileStore {
    let root =
        std::env::temp_dir().join(format!("cursor-backend-de-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    ConversationFileStore::new(root)
}

fn tool_result(turn: i64) -> HistoryEntry {
    HistoryEntry {
        turn_seq: turn,
        kind: "tool_result".into(),
        role: "tool".into(),
        payload: serde_json::value::RawValue::from_string("{}".into()).ok(),
        ..HistoryEntry::default()
    }
}

fn end<'a>(s: &'a ConversationFileStore, reason: &'a str, text: &'a str) -> PassEnd<'a> {
    PassEnd {
        store: s,
        conversation_id: "c1",
        request_id: "r1",
        turn_seq: 1,
        model_call_id: "m1",
        finish_reason: reason,
        text,
        request_max_tokens: 4096,
        continuations: 0,
        outbound: vec![],
        failure: None,
        appended: vec![],
    }
}

fn run(e: &mut PassEnd, tool: bool) -> Handled {
    let plan = done_plan(&DoneFacts {
        pending_bridges: 0,
        awaiting_user: false,
        finish_reason: e.finish_reason,
        had_tool: tool,
        existing_completion: None,
        terminal_tool: false,
        text: e.text,
    });
    carry_out(e, &plan, &PendingCompletion::default()).unwrap()
}

#[test]
fn empty_truncation_adds_one_note_then_closes() {
    let s = store("trunc");
    s.create("c1", AgentMode::Agent).unwrap();
    let mut e = end(&s, "length", "");
    assert_eq!(run(&mut e, false), Handled::RecoveredTruncation);
    assert_eq!(e.appended.len(), 1);
    assert_eq!(
        e.outbound,
        vec![
            DoneOutbound::RaiseOutputFloor(32768),
            DoneOutbound::SyncSummary,
            DoneOutbound::PublishCheckpoint,
            DoneOutbound::RequestResume
        ]
    );
    // the note is in the history: a second pass is not recovered again
    let mut e2 = end(&s, "length", "");
    assert_ne!(run(&mut e2, false), Handled::RecoveredTruncation);
    assert_eq!(s.load("c1").unwrap().unwrap().entries.len(), 1);
}

#[test]
fn continuation_is_limited_to_three() {
    let s = store("cont");
    s.create("c1", AgentMode::Agent).unwrap();
    for n in 1..=3 {
        let mut e = end(&s, "length", "partial");
        e.continuations = n - 1;
        assert_eq!(run(&mut e, false), Handled::ContinuedOutput, "{n}");
        assert_eq!(e.continuations, n);
    }
    // metadata each time, the reminder once
    let entries = s.load("c1").unwrap().unwrap().entries;
    assert_eq!(entries.iter().filter(|e| e.kind == "metadata").count(), 3);
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.kind == "prompt_context")
            .count(),
        1
    );
    let mut e = end(&s, "length", "partial");
    e.continuations = 3;
    assert_eq!(run(&mut e, false), Handled::FailedTruncated);
    assert!(matches!(
        e.outbound.last(),
        Some(DoneOutbound::FailTruncated(_))
    ));
}

#[test]
fn subagent_empty_stop_recovers_then_fails() {
    let s = store("sub");
    s.create("c1", AgentMode::Agent).unwrap();
    s.update_meta("c1", |c| {
        c.subagent_type_name = "explore".into();
        Ok(())
    })
    .unwrap();
    s.append("c1", vec![tool_result(1)]).unwrap();
    let mut e = end(&s, "stop", "");
    assert_eq!(run(&mut e, false), Handled::SubagentEmptyStop);
    assert!(e.failure.is_none());
    assert_eq!(e.outbound.last(), Some(&DoneOutbound::RequestResume));
    let mut e = end(&s, "stop", "");
    assert_eq!(run(&mut e, false), Handled::SubagentEmptyStop);
    let (code, cause) = e.failure.unwrap();
    assert_eq!(code, "empty_response");
    assert_eq!(cause, "subagent returned empty response after tool result");
    assert!(e.outbound.is_empty());
}

#[test]
fn plain_stop_completes() {
    let s = store("plain");
    s.create("c1", AgentMode::Agent).unwrap();
    let mut e = end(&s, "stop", "hello");
    assert_eq!(run(&mut e, false), Handled::Completed);
    assert!(matches!(
        e.outbound.as_slice(),
        [DoneOutbound::CompleteTurn(_)]
    ));
}
