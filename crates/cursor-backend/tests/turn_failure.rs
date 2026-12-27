use cursor_backend::app_error::Cause;
use cursor_backend::broker::{Broker, Opening, Phase, Status};
use cursor_backend::turn_failure::*;

fn cause(text: &str) -> Cause {
    Cause {
        text: text.into(),
        ..Cause::default()
    }
}

#[test]
fn terminal_code_resolution() {
    assert_eq!(resolve_terminal_code("", None), "unknown");
    assert_eq!(resolve_terminal_code(" ", Some(" x ")), "x");
    assert_eq!(resolve_terminal_code("unknown", Some("x")), "x");
    assert_eq!(resolve_terminal_code("unknown", Some(" ")), "unknown");
    assert_eq!(resolve_terminal_code(" given ", Some("x")), "given");
}

#[test]
fn normalising_a_failure() {
    let plain = normalize_stream_failure(" req-1 ", &cause("boom"), None, Special::None);
    assert_eq!(
        (plain.code, plain.trace_id.as_str()),
        ("internal_error", "req-1")
    );
    let over = normalize_stream_failure("r", &cause("x"), None, Special::BudgetExceeded);
    assert_eq!(
        (over.code, over.disposition),
        ("configuration_invalid", "blocked")
    );
    assert!(over.user_message.contains("Context"));
    let by_code = normalize_stream_failure(
        "r",
        &cause("x"),
        Some(COMPACTION_OVERFLOW_TERMINAL_CODE),
        Special::None,
    );
    assert_eq!(by_code.user_message, over.user_message);
    let invalid = normalize_stream_failure("r", &cause("x"), None, Special::BudgetInvalid);
    assert!(invalid.user_message.contains("预算"));
    // The status the cause carries still decides when nothing special applies.
    let limited = normalize_stream_failure(
        "r",
        &Cause {
            status: Some(429),
            ..cause("slow down")
        },
        None,
        Special::None,
    );
    assert_eq!(limited.code, "rate_limited");
}

#[test]
fn cause_text_is_one_short_line() {
    assert_eq!(format_cause("  a\r\nb\tc\nd  "), "a b c d");
    let long = "x".repeat(600);
    let got = format_cause(&long);
    assert_eq!(got.len(), 480 + "...(truncated)".len());
    assert!(got.ends_with("...(truncated)"));
}

#[test]
fn failure_entry_and_terminal_failure() {
    let error = normalize_stream_failure("r1", &cause("boom"), None, Special::None);
    let entry = failure_entry(4, "r1", false, "unknown", &error, 2);
    let payload: serde_json::Value = serde_json::from_str(entry.payload.unwrap().get()).unwrap();
    assert_eq!(payload["type"], "failed");
    assert_eq!(payload["value"]["error_code"], "internal_error");
    assert_eq!(payload["value"]["retry_attempt"], 2);
    assert_eq!(payload["value"]["trace_id"], "r1");
    for (terminal, code) in [(true, "unknown"), (false, "provider_error")] {
        let entry = failure_entry(4, "r1", terminal, code, &error, 0);
        let payload: serde_json::Value =
            serde_json::from_str(entry.payload.unwrap().get()).unwrap();
        assert_eq!(payload["type"], "provider_error");
    }
    let failure = terminal_failure("unknown", &error, 2);
    assert_eq!(
        (failure.code.as_str(), failure.app_error_code.as_str()),
        ("unknown", "internal_error")
    );
    assert_eq!(failure.retry_attempts, 2);
    assert_eq!(failure.message, error.user_message);
}

#[tokio::test]
async fn failing_a_stream_once() {
    let broker = Broker::new();
    broker.open(Opening::new("r")).unwrap();
    let error = normalize_stream_failure("r", &cause("boom"), None, Special::None);
    let failure = terminal_failure("unknown", &error, 0);
    assert!(fail_if_non_terminal(&broker, "r", failure.clone()).unwrap());
    assert_eq!(
        broker.with("r", |s| (s.status, s.phase)),
        Some((Status::Failed, Phase::Failed))
    );
    // Over already: nothing more is done.
    assert!(!fail_if_non_terminal(&broker, "r", failure.clone()).unwrap());
    assert!(!fail_if_non_terminal(&broker, "gone", failure).unwrap());
}
