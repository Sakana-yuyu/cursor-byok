use cursor_backend::history::HistoryEntry;
use cursor_backend::subagent_recovery::*;

fn e(turn: i64, kind: &str, payload: Option<&str>) -> HistoryEntry {
    HistoryEntry {
        turn_seq: turn,
        kind: kind.into(),
        payload: payload.and_then(|p| serde_json::value::RawValue::from_string(p.into()).ok()),
        ..HistoryEntry::default()
    }
}

#[test]
fn not_applicable_cases() {
    let es = vec![e(1, "tool_result", None)];
    for (fr, tx, sub, turn) in [
        ("length", "", "explore", 1),
        ("stop", "hi", "explore", 1),
        ("stop", "", "  ", 1),
        ("stop", "", "explore", 2),
        ("stop", "", "explore", 0),
    ] {
        assert!(
            matches!(decide(fr, tx, sub, &es, turn, "r"), Decision::NotApplicable),
            "{fr} {tx} {sub} {turn}"
        );
    }
    assert!(matches!(
        decide(" stop ", "  ", "x", &es, 1, "r"),
        Decision::Recover(_)
    ));
}

#[test]
fn recover_then_fail() {
    let mut es = vec![e(1, "tool_result", None)];
    let Decision::Recover(entry) = decide("stop", "", "explore", &es, 1, " r1 ") else {
        panic!("expected recover");
    };
    assert_eq!(entry.kind, "prompt_context");
    assert_eq!(entry.request_id, "r1");
    let p = entry.payload.as_ref().unwrap().get().to_owned();
    assert!(p.contains(EMPTY_STOP_SOURCE) && p.contains("\\u003csystem_reminder\\u003e"));
    es.push(*entry);
    assert!(matches!(
        decide("stop", "", "explore", &es, 1, "r1"),
        Decision::Fail
    ));
    // a note from another turn, or unparseable payloads, do not count
    let other = vec![
        e(1, "tool_result", None),
        e(
            2,
            "prompt_context",
            Some(r#"{"source":"subagent_empty_stop_recovery"}"#),
        ),
        e(1, "prompt_context", Some(r#""bad""#)),
    ];
    assert!(matches!(
        decide("stop", "", "explore", &other, 1, "r"),
        Decision::Recover(_)
    ));
}

#[test]
fn max_output_tokens_recovery() {
    for r in ["max_output_tokens", " max_tokens", "length", "incomplete "] {
        assert!(is_max_output_tokens_truncation(r));
    }
    for r in ["", "stop", "content_filter"] {
        assert!(!is_max_output_tokens_truncation(r));
    }
    assert_eq!(next_recovery_floor(0), 32768);
    assert_eq!(next_recovery_floor(32767), 32768);
    assert_eq!(next_recovery_floor(32768), 32768);
    assert_eq!(next_recovery_floor(50000), 50000);
    let TruncationRecovery::Recover { entry, floor } = decide_max_output_tokens(&[], 1, "r", 4096)
    else {
        panic!()
    };
    assert_eq!(floor, 32768);
    // noted once, and only for this turn
    let es = vec![*entry];
    assert!(matches!(
        decide_max_output_tokens(&es, 1, "r", 4096),
        TruncationRecovery::NotApplicable
    ));
    assert!(matches!(
        decide_max_output_tokens(&es, 2, "r", 4096),
        TruncationRecovery::Recover { .. }
    ));
}
