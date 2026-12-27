//! The turn's pending completion and timer keys against what Go answered.

use cursor_backend::turn::{Disposition, PendingCompletion, TimerKind, Usage};
use serde_json::Value;

fn disposition(name: &str) -> Disposition {
    match name {
        "" => Disposition::None,
        "resume_after_external" => Disposition::ResumeAfterExternal,
        "complete_after_external" => Disposition::CompleteAfterExternal,
        other => panic!("unknown disposition {other}"),
    }
}

fn completion(value: &Value) -> PendingCompletion {
    let text = |key: &str| value[key].as_str().unwrap().to_owned();
    let usage = &value["Usage"];
    let count = |key: &str| usage[key].as_i64().unwrap();
    let flag = |key: &str| usage[key].as_bool().unwrap();
    PendingCompletion {
        conversation_id: text("Conv"),
        request_id: text("Req"),
        turn_seq: value["Turn"].as_i64().unwrap(),
        model_call_id: text("Call"),
        provider_pass: i32::try_from(value["Pass"].as_i64().unwrap()).unwrap(),
        usage: Usage {
            input_tokens: count("In"),
            output_tokens: count("Out"),
            cache_read_tokens: count("CR"),
            cache_write_tokens: count("CW"),
            usage_present: flag("P"),
            cache_read_present: flag("CRP"),
            cache_write_present: flag("CWP"),
        },
        disposition: disposition(value["Disposition"].as_str().unwrap()),
    }
}

fn kind(name: &str) -> TimerKind {
    [
        TimerKind::NonStreamingRecovery,
        TimerKind::InteractionTimeout,
        TimerKind::ShellForeground,
        TimerKind::ShellTransportClose,
        TimerKind::CheckpointBlobs,
        TimerKind::OrphanCancel,
        TimerKind::TurnStale,
        TimerKind::ProviderRetry,
    ]
    .into_iter()
    .find(|kind| kind.as_str() == name)
    .unwrap_or_else(|| panic!("unknown timer kind {name}"))
}

#[test]
fn completions_dispositions_and_timer_keys_match_go() {
    let golden = include_str!("golden/completion.jsonl");
    let mut rows = 0;
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        match row["op"].as_str().unwrap() {
            "merge" => {
                let existing = (!row["existing"].is_null()).then(|| completion(&row["existing"]));
                let merged =
                    PendingCompletion::merged(existing.as_ref(), completion(&row["incoming"]));
                assert_eq!(merged, completion(&row["out"]), "{line}");
            }
            "external" => {
                let got = Disposition::for_external_results(
                    row["reason"].as_str().unwrap(),
                    row["force"].as_bool().unwrap(),
                    row["had"].as_bool().unwrap(),
                );
                assert_eq!(got.as_str(), row["out"].as_str().unwrap(), "{line}");
            }
            "key" => {
                let key = kind(row["kind"].as_str().unwrap()).key(row["exec"].as_str().unwrap());
                assert_eq!(key, row["out"].as_str().unwrap(), "{line}");
            }
            other => panic!("unknown op {other}"),
        }
        rows += 1;
    }
    assert_eq!(rows, 664);
}

#[test]
fn the_watchdog_key_is_the_one_the_broker_stops() {
    assert_eq!(
        TimerKind::TurnStale.key(""),
        cursor_backend::broker::TURN_STALE_TIMER
    );
}

#[test]
fn any_counted_token_makes_usage_count() {
    assert!(!Usage::default().has_any());
    for usage in [
        Usage {
            input_tokens: 1,
            ..Usage::default()
        },
        Usage {
            output_tokens: 1,
            ..Usage::default()
        },
        Usage {
            cache_read_tokens: 1,
            ..Usage::default()
        },
        Usage {
            cache_write_tokens: 1,
            ..Usage::default()
        },
    ] {
        assert!(usage.has_any());
    }
    // Being reported without a count is not counting.
    let present = Usage {
        usage_present: true,
        ..Usage::default()
    };
    assert!(!present.has_any());
}

#[test]
fn the_exec_watchdog_has_its_own_timer_per_exec() {
    assert_eq!(TimerKind::ExecWatchdog.as_str(), "exec_watchdog");
    assert_eq!(TimerKind::ExecWatchdog.key("e1"), "exec_watchdog:e1");
}

mod timer_route {
    use cursor_backend::turn::{ExecNow, TimerKind, TimerRoute};

    const STUCK: ExecNow<'static> = ExecNow {
        message_id: 7,
        stream_state: "transport_closed",
    };

    #[test]
    fn a_stuck_exec_is_recovered_once_the_timer_still_matches() {
        use TimerKind::*;
        assert_eq!(
            NonStreamingRecovery.route(Some(STUCK), 7, false),
            TimerRoute::RecoverNonStreamingExec
        );
        assert_eq!(
            NonStreamingRecovery.route(Some(STUCK), 7, true),
            TimerRoute::RecoverNonStreamingExec,
            "the stream ending does not matter to a one-shot exec"
        );
        assert_eq!(
            ShellTransportClose.route(Some(STUCK), 7, false),
            TimerRoute::RecoverShellTransportClosed
        );
        assert_eq!(
            ShellTransportClose.route(Some(STUCK), 7, true),
            TimerRoute::Ignore
        );
    }

    #[test]
    fn an_exec_that_moved_on_is_left_alone() {
        use TimerKind::*;
        let moved = ExecNow {
            stream_state: "exited",
            ..STUCK
        };
        let other = ExecNow {
            message_id: 8,
            ..STUCK
        };
        for kind in [NonStreamingRecovery, ShellTransportClose] {
            assert_eq!(kind.route(None, 7, false), TimerRoute::Ignore);
            assert_eq!(kind.route(Some(moved), 7, false), TimerRoute::Ignore);
            assert_eq!(kind.route(Some(other), 7, false), TimerRoute::Ignore);
        }
    }

    #[test]
    fn the_other_timers_go_to_their_own_handlers() {
        use TimerKind::*;
        let cases = [
            (ShellForeground, TimerRoute::RecoverShellForeground),
            (ExecWatchdog, TimerRoute::ExecWatchdog),
            (InteractionTimeout, TimerRoute::InteractionTimeout),
            (TurnStale, TimerRoute::TurnStale),
            (ProviderRetry, TimerRoute::ProviderRetry),
            (CheckpointBlobs, TimerRoute::CheckpointBlobs),
            (OrphanCancel, TimerRoute::OrphanCancel),
        ];
        for (kind, route) in cases {
            assert_eq!(kind.route(None, 0, true), route, "{kind:?}");
        }
    }
}
