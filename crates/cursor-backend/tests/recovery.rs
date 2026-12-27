//! The retry rules against what Go answered, and the counting that Go does
//! inside larger functions.

use std::time::Duration;

use cursor_backend::recovery::{
    ContextRecovery, HttpFailure, Overflow, Recovery, halved_context_window,
    is_max_tokens_exceeded, next_output_floor, parse_max_tokens_limit, stream_retry_delay,
};
use serde_json::Value;

#[test]
fn the_pure_rules_match_go() {
    let golden = include_str!("golden/recovery.jsonl");
    let mut rows = 0;
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let text = row["text"].as_str().unwrap_or("");
        match row["op"].as_str().unwrap() {
            "parse" => assert_eq!(
                parse_max_tokens_limit(text),
                row["out"].as_i64().unwrap(),
                "{line}"
            ),
            "http" => {
                let failure = HttpFailure {
                    status: i32::try_from(row["status"].as_i64().unwrap()).unwrap(),
                    message: text,
                };
                assert_eq!(
                    is_max_tokens_exceeded(Some(failure), text),
                    row["out"].as_bool().unwrap(),
                    "{line}"
                );
                if row["wrapped"].as_bool().unwrap() {
                    // A wrapped failure is still found; its text only is not
                    // what decides.
                    let wrapped = format!("outer: {text}");
                    assert_eq!(
                        is_max_tokens_exceeded(Some(failure), &wrapped),
                        row["out"].as_bool().unwrap()
                    );
                }
            }
            "plain" => {
                if row["nil"].as_bool() != Some(true) {
                    assert_eq!(
                        is_max_tokens_exceeded(None, text),
                        row["out"].as_bool().unwrap(),
                        "{line}"
                    );
                }
            }
            "floor" => assert_eq!(
                next_output_floor(row["previous"].as_i64().unwrap()),
                row["out"].as_i64().unwrap(),
                "{line}"
            ),
            "delay" => {
                let attempt = row["attempt"].as_i64().unwrap();
                // Go's other attempts, below 1, wait the longest.
                let got = stream_retry_delay(u32::try_from(attempt.max(0)).unwrap());
                assert_eq!(
                    i64::try_from(got.as_millis()).unwrap(),
                    row["out"].as_i64().unwrap(),
                    "{line}"
                );
            }
            other => panic!("{other}"),
        }
        rows += 1;
    }
    assert_eq!(rows, 119);
}

fn overflow() -> Overflow {
    Overflow {
        context_window_tokens: 100_000,
        estimated_input_tokens: 110_000,
        max_output_tokens: 8000,
        ..Overflow::default()
    }
}

#[test]
fn a_rejected_request_is_narrowed_twice_and_then_stands() {
    let mut recovery = Recovery::default();
    assert!(!recovery.budget_was_narrowed());
    // gap = 110000 + 8000 + 1024 - 100000 = 19024; reserve = gap + 8000.
    assert_eq!(
        recovery.context_overflow(&overflow(), false),
        ContextRecovery::Retry {
            attempt: 1,
            ceiling_tokens: 100_000
        }
    );
    assert_eq!(recovery.context_budget_retry_reserve_tokens, 27_024);
    assert!(recovery.budget_was_narrowed());
    // A smaller window narrows the ceiling; a larger one does not.
    let smaller = Overflow {
        context_window_tokens: 60_000,
        ..overflow()
    };
    assert_eq!(
        recovery.context_overflow(&smaller, false),
        ContextRecovery::Retry {
            attempt: 2,
            ceiling_tokens: 60_000
        }
    );
    // gap = 110000 + 8000 + 1024 - 60000 = 59024.
    assert_eq!(
        recovery.context_budget_retry_reserve_tokens,
        27_024 + 67_024
    );
    assert_eq!(
        recovery.context_overflow(&overflow(), false),
        ContextRecovery::Exhausted
    );
    assert_eq!(recovery.context_budget_ceiling_tokens, 60_000);
    // A new turn is held to nothing again.
    recovery.begin_turn();
    assert_eq!(recovery, Recovery::default());
}

#[test]
fn a_larger_window_does_not_raise_the_ceiling_and_the_gap_is_at_least_1024() {
    let mut recovery = Recovery::default();
    let roomy = Overflow {
        context_window_tokens: 500_000,
        estimated_input_tokens: 10,
        max_output_tokens: 5,
        ..Overflow::default()
    };
    recovery.context_overflow(&roomy, false);
    assert_eq!(recovery.context_budget_retry_reserve_tokens, 1024 + 5);
    let larger = Overflow {
        context_window_tokens: 900_000,
        ..roomy
    };
    recovery.context_overflow(&larger, false);
    assert_eq!(recovery.context_budget_ceiling_tokens, 500_000);
}

#[test]
fn a_rejection_is_not_this_ones_once_the_reply_was_under_way() {
    for case in [
        Overflow {
            output_started: true,
            ..overflow()
        },
        Overflow {
            mid_stream_interrupted: true,
            ..overflow()
        },
        Overflow {
            context_window_tokens: 0,
            ..overflow()
        },
    ] {
        let mut recovery = Recovery::default();
        assert_eq!(
            recovery.context_overflow(&case, false),
            ContextRecovery::NotApplicable
        );
        assert_eq!(recovery, Recovery::default());
    }
    let mut recovery = Recovery::default();
    assert_eq!(
        recovery.context_overflow(&overflow(), true),
        ContextRecovery::NotApplicable
    );
    // Even with no tries left, a reply under way is not this one's business.
    recovery.context_budget_retries = 2;
    assert_eq!(
        recovery.context_overflow(&overflow(), true),
        ContextRecovery::NotApplicable
    );
}

#[test]
fn the_compaction_reserve_is_kept_between_a_quarter_and_seven_tenths_of_the_window() {
    let mut recovery = Recovery::default();
    assert_eq!(recovery.compaction_reserve_tokens(0), 10_000);
    assert_eq!(recovery.compaction_reserve_tokens(1_000_000), 10_000);
    assert_eq!(recovery.compaction_reserve_tokens(20_000), 5000);
    assert_eq!(recovery.compaction_reserve_tokens(3), 1);
    recovery.context_budget_retry_reserve_tokens = 50_000;
    assert_eq!(recovery.compaction_reserve_tokens(1_000_000), 50_000);
    assert_eq!(recovery.compaction_reserve_tokens(60_000), 42_000);
    assert_eq!(recovery.compaction_reserve_tokens(0), 50_000);
    assert_eq!(recovery.compaction_reserve_tokens(-8), 50_000);
}

#[test]
fn a_rejected_max_tokens_is_narrowed_twice() {
    let mut recovery = Recovery::default();
    assert_eq!(recovery.max_tokens_exceeded(4096), Some(4096));
    assert_eq!(recovery.max_tokens_cap, 4096);
    // Nothing named: the last cap is halved.
    assert_eq!(recovery.max_tokens_exceeded(0), Some(2048));
    assert_eq!(recovery.max_tokens_exceeded(100), None);
    assert_eq!(
        (recovery.max_tokens_attempts, recovery.max_tokens_cap),
        (2, 2048)
    );

    let mut recovery = Recovery::default();
    assert_eq!(
        recovery.max_tokens_exceeded(0),
        Some(2048),
        "nothing to go by"
    );
    let mut recovery = Recovery {
        max_tokens_cap: 1,
        ..Recovery::default()
    };
    assert_eq!(recovery.max_tokens_exceeded(-3), Some(1), "never below one");
    assert_eq!(recovery.capped(10), (1, true));
    assert_eq!(recovery.capped(1), (1, false));
    assert_eq!(Recovery::default().capped(10), (10, false));
}

#[test]
fn a_truncated_reply_asks_for_a_floor_that_is_used_up_once() {
    let mut recovery = Recovery::default();
    assert_eq!(recovery.arm_output_floor(), 32768);
    assert_eq!(recovery.take_output_floor(), 32768);
    assert_eq!(recovery.take_output_floor(), 0);
    recovery.request_max_tokens = 64_000;
    assert_eq!(recovery.arm_output_floor(), 64_000);
}

#[test]
fn compaction_and_continuation_tries_are_counted_when_they_start() {
    let mut recovery = Recovery::default();
    assert!(recovery.first_overflow() && recovery.may_compact_overflow());
    assert_eq!(recovery.overflow_compaction_started(), 1);
    assert!(!recovery.first_overflow() && recovery.may_compact_overflow());
    assert_eq!(recovery.overflow_compaction_started(), 2);
    assert!(!recovery.may_compact_overflow());
    assert_eq!(recovery.recent_tail_turns(5), 2);
    assert_eq!(Recovery::default().recent_tail_turns(5), 4);
    assert_eq!(recovery.recent_tail_turns(1), 1);

    let mut recovery = Recovery::default();
    assert!(recovery.may_compact_preflight(false));
    assert!(!recovery.may_compact_preflight(true));
    assert_eq!(recovery.preflight_compaction_started(), 1);
    assert!(!recovery.may_compact_preflight(false));

    let mut recovery = Recovery::default();
    assert_eq!(recovery.stream_retry(), Some((1, Duration::from_secs(2))));
    assert_eq!(recovery.stream_retry(), Some((2, Duration::from_secs(5))));
    assert_eq!(recovery.stream_retry(), Some((3, Duration::from_secs(10))));
    assert_eq!(recovery.stream_retry(), None);
    assert_eq!(
        (
            recovery.output_continuation(),
            recovery.output_continuation()
        ),
        (Some(1), Some(2))
    );
    assert_eq!(recovery.output_continuation(), Some(3));
    assert_eq!(recovery.output_continuation(), None);
    // A new turn leaves these counts alone, as in Go.
    recovery.begin_turn();
    assert_eq!(
        (recovery.stream_retries, recovery.output_continuations),
        (3, 3)
    );
}

#[test]
fn a_window_is_halved_down_to_the_floor() {
    assert_eq!(halved_context_window(1_000_000), Some(500_000));
    assert_eq!(halved_context_window(40_000), Some(32_000));
    assert_eq!(halved_context_window(32_001), Some(32_000));
    assert_eq!(halved_context_window(32_000), None);
    assert_eq!(halved_context_window(0), None);
}

#[test]
fn the_text_of_a_refusal_is_read_in_any_case() {
    assert!(is_max_tokens_exceeded(
        None,
        "Error: MAX_TOKENS Exceeds Limit (4096) STATUS=400"
    ));
    assert!(is_max_tokens_exceeded(
        None,
        "MAX_TOKENS EXCEEDS LIMIT MAX_TOKENS_TOO_LARGE"
    ));
    assert_eq!(parse_max_tokens_limit("exceeds limit (0)"), 0);
}
