//! When a waiting turn is taken for stuck and when a stream whose client left
//! is given up on, against what Go decided for the same streams.

use std::time::{Duration, Instant};

use cursor_backend::broker::{Phase, Status};
use cursor_backend::watchdog::{
    DEFAULT_TURN_STALE_TIMEOUT, ORPHAN_CANCEL_MAX_DEFERRALS, OrphanCancel, OrphanState,
    StreamShape, TURN_STALE_GRACE, TURN_STALE_MIN_DELAY, TurnStale, TurnState, Watchdog,
    awaiting_user, has_delegation_aggregate, is_turn_stale_protected, provider_retry_due,
    shell_transport_close_pending, transport_close_pending, watch_for_orphan,
};
use serde_json::Value;

fn phase(name: &str) -> Phase {
    match name {
        "idle" => Phase::Idle,
        "provider_running" => Phase::ProviderRunning,
        "waiting_external" => Phase::WaitingExternal,
        "awaiting_user" => Phase::AwaitingUser,
        "completed" => Phase::Completed,
        other => panic!("{other}"),
    }
}

fn status(name: &str) -> Status {
    match name {
        "created" => Status::Created,
        "streaming" => Status::Streaming,
        "completed" => Status::Completed,
        "canceled" => Status::Canceled,
        "failed" => Status::Failed,
        other => panic!("{other}"),
    }
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

#[test]
fn the_watchdogs_decide_what_go_decided() {
    let golden = include_str!("golden/watchdog.jsonl");
    let now = Instant::now();
    let (mut stale, mut orphan, mut forced, mut unrun) = (0, 0, 0, 0);
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let execs = strings(&row["execs"]);
        let interactions = strings(&row["interactions"]);
        let delegation = has_delegation_aggregate(execs.iter().copied());
        assert_eq!(row["delegation"].as_bool(), Some(delegation), "{line}");
        let provider_active = row["providerActive"].as_bool().unwrap();
        let status = status(row["status"].as_str().unwrap());
        match row["op"].as_str().unwrap() {
            "stale" => {
                let awaiting = awaiting_user(interactions.iter().copied());
                assert_eq!(row["awaiting"].as_bool(), Some(awaiting), "{line}");
                let mut watchdog = Watchdog {
                    grace_started_at: row["grace"].as_bool().unwrap().then_some(now),
                    ..Watchdog::default()
                };
                let decision = watchdog.turn_stale(
                    &TurnState {
                        phase: phase(row["phase"].as_str().unwrap()),
                        status,
                        provider_active,
                        delegation_active: delegation,
                        awaiting_user: awaiting,
                    },
                    now,
                );
                if row["forced"].as_bool() == Some(true) {
                    assert_eq!(decision, TurnStale::ForceComplete, "{line}");
                    forced += 1;
                } else {
                    // Go sets the watchdog again when the turn still waits,
                    // and when it enters its grace.
                    let timer = matches!(
                        decision,
                        TurnStale::Leave { rearm: true } | TurnStale::EnterGrace
                    );
                    assert_eq!(row["timerAfter"].as_bool(), Some(timer), "{line}");
                    assert_eq!(
                        row["graceAfter"].as_bool(),
                        Some(watchdog.grace_started_at.is_some()),
                        "{line}"
                    );
                }
                stale += 1;
            }
            "orphan" => {
                let deferrals = u32::try_from(row["deferrals"].as_u64().unwrap()).unwrap();
                let mut watchdog = Watchdog {
                    orphan_deferrals: deferrals,
                    ..Watchdog::default()
                };
                let decision = watchdog.orphan_cancel(&OrphanState {
                    subscribers: usize::try_from(row["subscribers"].as_u64().unwrap()).unwrap(),
                    status,
                    provider_active,
                    pending_work: execs.len() + interactions.len(),
                    delegation_active: delegation,
                });
                if row["unrun"].as_bool() == Some(true) {
                    assert!(
                        matches!(decision, OrphanCancel::GiveUp { .. } | OrphanCancel::Cancel),
                        "{line}"
                    );
                    unrun += 1;
                } else {
                    let deferred = matches!(decision, OrphanCancel::Defer { .. });
                    assert_eq!(row["timerAfter"].as_bool(), Some(deferred), "{line}");
                    assert_eq!(
                        row["deferralsAfter"].as_u64(),
                        Some(u64::from(watchdog.orphan_deferrals)),
                        "{line}"
                    );
                }
                orphan += 1;
            }
            other => panic!("{other}"),
        }
    }
    assert_eq!(stale + orphan, 600);
    assert!(forced > 5 && unrun > 5 && stale > 200 && orphan > 200);
}

#[test]
fn the_delay_is_what_is_configured_but_not_under_thirty_seconds() {
    let mut watchdog = Watchdog::default();
    let now = Instant::now();
    assert_eq!(watchdog.turn_stale_delay(None), DEFAULT_TURN_STALE_TIMEOUT);
    assert_eq!(
        watchdog.turn_stale_delay(Some(Duration::from_secs(300))),
        Duration::from_secs(300)
    );
    assert_eq!(
        watchdog.turn_stale_delay(Some(Duration::from_secs(5))),
        TURN_STALE_MIN_DELAY
    );
    assert_eq!(
        watchdog.turn_stale_delay(Some(TURN_STALE_MIN_DELAY)),
        TURN_STALE_MIN_DELAY
    );
    watchdog.grace_started_at = Some(now);
    assert_eq!(
        watchdog.turn_stale_delay(Some(Duration::from_secs(300))),
        TURN_STALE_GRACE
    );
    // Without anyone to ask, the grace does not matter.
    assert_eq!(watchdog.turn_stale_delay(None), DEFAULT_TURN_STALE_TIMEOUT);
    watchdog.left_waiting();
    assert_eq!(watchdog.grace_started_at, None);
}

fn waiting() -> TurnState {
    TurnState {
        phase: Phase::WaitingExternal,
        status: Status::Streaming,
        provider_active: false,
        delegation_active: false,
        awaiting_user: false,
    }
}

#[test]
fn a_stuck_turn_gets_grace_once_and_is_then_completed() {
    let now = Instant::now();
    let mut watchdog = Watchdog::default();
    assert_eq!(watchdog.turn_stale(&waiting(), now), TurnStale::EnterGrace);
    assert_eq!(watchdog.grace_started_at, Some(now));
    assert_eq!(
        watchdog.turn_stale(&waiting(), now),
        TurnStale::ForceComplete
    );
    // Progress in between is not stuck, and keeps the watch.
    let busy = TurnState {
        provider_active: true,
        ..waiting()
    };
    assert_eq!(
        watchdog.turn_stale(&busy, now),
        TurnStale::Leave { rearm: true }
    );
    assert!(
        watchdog.grace_started_at.is_some(),
        "grace is kept until the wait is left"
    );
    for turn in [
        TurnState {
            delegation_active: true,
            ..waiting()
        },
        TurnState {
            awaiting_user: true,
            ..waiting()
        },
    ] {
        assert_eq!(
            watchdog.turn_stale(&turn, now),
            TurnStale::Leave { rearm: true }
        );
    }
    // A turn that is not waiting, or is over, is not watched again.
    let idle = TurnState {
        phase: Phase::Idle,
        ..waiting()
    };
    assert_eq!(
        watchdog.turn_stale(&idle, now),
        TurnStale::Leave { rearm: false }
    );
    let over = TurnState {
        status: Status::Failed,
        ..waiting()
    };
    assert_eq!(
        watchdog.turn_stale(&over, now),
        TurnStale::Leave { rearm: false }
    );
}

fn gone() -> OrphanState {
    OrphanState {
        subscribers: 0,
        status: Status::Streaming,
        provider_active: true,
        pending_work: 0,
        delegation_active: false,
    }
}

#[test]
fn a_stream_whose_client_left_is_let_be_twelve_times_then_given_up_on() {
    let mut watchdog = Watchdog::default();
    for count in 1..=ORPHAN_CANCEL_MAX_DEFERRALS {
        assert_eq!(
            watchdog.orphan_cancel(&gone()),
            OrphanCancel::Defer { deferrals: count }
        );
    }
    assert_eq!(
        watchdog.orphan_cancel(&gone()),
        OrphanCancel::GiveUp { deferrals: 13 }
    );
    // Each of the ways to be busy defers.
    for busy in [
        OrphanState {
            provider_active: false,
            pending_work: 1,
            ..gone()
        },
        OrphanState {
            provider_active: false,
            delegation_active: true,
            ..gone()
        },
    ] {
        assert!(matches!(
            Watchdog::default().orphan_cancel(&busy),
            OrphanCancel::Defer { deferrals: 1 }
        ));
    }
    // Nothing runs: cancel, and leave the count alone.
    let idle = OrphanState {
        provider_active: false,
        ..gone()
    };
    let mut watchdog = Watchdog::default();
    assert_eq!(watchdog.orphan_cancel(&idle), OrphanCancel::Cancel);
    assert_eq!(watchdog.orphan_deferrals, 0);
    // The client is back, or the stream over.
    for left_alone in [
        OrphanState {
            subscribers: 1,
            ..gone()
        },
        OrphanState {
            status: Status::Completed,
            ..gone()
        },
    ] {
        assert_eq!(watchdog.orphan_cancel(&left_alone), OrphanCancel::Ignore);
    }
    assert_eq!(watchdog.orphan_deferrals, 0);
}

#[test]
fn only_a_stream_with_something_to_lose_is_watched_for_its_client_leaving() {
    let empty = StreamShape {
        conversation_id: " ",
        status: Status::Created,
        provider_active: false,
        pending_execs: 0,
        pending_interactions: 0,
        backlog: 0,
    };
    assert!(!watch_for_orphan(&empty));
    for something in [
        StreamShape {
            conversation_id: "c",
            ..empty
        },
        StreamShape {
            provider_active: true,
            ..empty
        },
        StreamShape {
            pending_execs: 1,
            ..empty
        },
        StreamShape {
            pending_interactions: 1,
            ..empty
        },
        StreamShape {
            backlog: 1,
            ..empty
        },
    ] {
        assert!(watch_for_orphan(&something));
        let over = StreamShape {
            status: Status::Canceled,
            ..something
        };
        assert!(!watch_for_orphan(&over));
    }
}

#[test]
fn the_timers_of_a_closed_transport_and_a_retry_look_before_they_act() {
    assert!(transport_close_pending(Some((7, "transport_closed")), 7));
    assert!(!transport_close_pending(Some((7, "transport_closed")), 8));
    assert!(!transport_close_pending(Some((7, "open")), 7));
    assert!(!transport_close_pending(None, 7));
    assert!(shell_transport_close_pending(
        Some((7, "transport_closed")),
        Status::Streaming,
        7
    ));
    assert!(!shell_transport_close_pending(
        Some((7, "transport_closed")),
        Status::Failed,
        7
    ));
    assert!(!shell_transport_close_pending(None, Status::Streaming, 7));

    assert!(provider_retry_due(false, Status::Streaming, true, 0));
    assert!(!provider_retry_due(true, Status::Streaming, true, 0));
    assert!(!provider_retry_due(false, Status::Completed, true, 0));
    assert!(!provider_retry_due(false, Status::Streaming, false, 0));
    assert!(!provider_retry_due(false, Status::Streaming, true, 1));
}

#[test]
fn long_running_execs_are_left_to_their_own_watchdog() {
    for kind in ["subagent", "delegation_aggregate", " subagent "] {
        assert!(is_turn_stale_protected(kind));
    }
    for kind in ["", "shell", "read", "Subagent"] {
        assert!(!is_turn_stale_protected(kind));
    }
    assert!(has_delegation_aggregate([" delegation_aggregate "]));
    assert!(!has_delegation_aggregate(["subagent", ""]));
}

#[test]
fn the_waits_are_what_go_waits() {
    use cursor_backend::watchdog::ORPHAN_CANCEL_RECHECK_INTERVAL;
    assert_eq!(TURN_STALE_MIN_DELAY.as_secs(), 30);
    assert_eq!(DEFAULT_TURN_STALE_TIMEOUT.as_secs(), 120);
    assert_eq!(TURN_STALE_GRACE.as_secs(), 60);
    assert_eq!(ORPHAN_CANCEL_RECHECK_INTERVAL.as_secs(), 600);
    assert_eq!(ORPHAN_CANCEL_MAX_DEFERRALS, 12);
}
