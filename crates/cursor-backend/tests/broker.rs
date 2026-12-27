//! Does to the broker what Go's broker was recorded doing, and compares what
//! each step returned and what the streams looked like after it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::broker::{Broker, BrokerError, Event, Failure, Opening, Phase, Status};
use cursor_backend::history::ConversationFileStore;
use cursor_backend::inbound::Session;
use cursor_proto::agent::v1::AgentMode;
use serde_json::{Value, json};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn outcome(result: Result<(), BrokerError>) -> Value {
    match result {
        Ok(()) => "<nil>".into(),
        Err(error) => error.to_string().into(),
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

fn phase(name: &str) -> Phase {
    match name {
        "idle" => Phase::Idle,
        "provider_running" => Phase::ProviderRunning,
        "waiting_external" => Phase::WaitingExternal,
        "awaiting_user" => Phase::AwaitingUser,
        "compacting" => Phase::Compacting,
        "checkpointing" => Phase::Checkpointing,
        "completed" => Phase::Completed,
        "failed" => Phase::Failed,
        "canceled" => Phase::Canceled,
        other => panic!("{other}"),
    }
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Created => "created",
        Status::Streaming => "streaming",
        Status::Completed => "completed",
        Status::Canceled => "canceled",
        Status::Failed => "failed",
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::ProviderRunning => "provider_running",
        Phase::WaitingExternal => "waiting_external",
        Phase::AwaitingUser => "awaiting_user",
        Phase::Compacting => "compacting",
        Phase::Checkpointing => "checkpointing",
        Phase::Completed => "completed",
        Phase::Failed => "failed",
        Phase::Canceled => "canceled",
    }
}

fn snapshot(broker: &Broker, canceled: &Mutex<HashMap<String, usize>>) -> Value {
    let mut out = serde_json::Map::new();
    for id in ["r1", "r2", "r3"] {
        let Some(state) = broker.with(id, |stream| {
            let events: Vec<Value> = stream
                .backlog
                .iter()
                .map(|event| {
                    json!([
                        event.end,
                        event.error_code,
                        event.error_message,
                        event.trace_id,
                        event.app_error_code,
                        event.disposition,
                        event.retry_attempts
                    ])
                })
                .collect();
            json!({
                "status": status_name(stream.status),
                "phase": phase_name(stream.phase),
                "conv": stream.conversation_id,
                "turn": stream.turn_seq,
                "model": stream.selected.model_id,
                "name": stream.selected.model_name,
                "mode": stream.mode as i32,
                "text": stream.latest_user_text,
                "subs": stream.subscriber_count(),
                "start": stream.backlog_start,
                "provider": stream.provider_active,
                "canceled": canceled.lock().unwrap().get(id).copied().unwrap_or(0),
                "events": events,
            })
        }) else {
            continue;
        };
        out.insert(id.into(), state);
    }
    Value::Object(out)
}

fn sorted(mut ids: Vec<String>) -> Value {
    ids.sort();
    json!(ids)
}

#[tokio::test(start_paused = true)]
async fn the_broker_does_what_go_does() {
    let golden = include_str!("golden/broker.jsonl");
    let history = std::env::temp_dir().join(format!("cursor-broker-{}", std::process::id()));
    let store = ConversationFileStore::new(&history);
    for (scenario, line) in golden.lines().enumerate() {
        let steps: Vec<Value> = serde_json::from_str(line).unwrap();
        let broker = Broker::with_retention(Duration::from_millis(40));
        let removed = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = Arc::clone(&removed);
        broker.on_removed(move |info| {
            log.lock().unwrap().push(json!([
                info.request_id,
                info.conversation_id,
                info.turn_seq
            ]));
        });
        let live = cursor_backend::broker::LiveSession {
            broker: &broker,
            store: &store,
            channel_name: |_: &str| None,
        };
        let canceled = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        for (number, step) in steps.iter().enumerate() {
            let at = format!("scenario {scenario}, step {number}, {}", step["op"]);
            let request = text(&step["request"]);
            let result: Value = match text(&step["op"]) {
                "open" => {
                    let mode = AgentMode::try_from(step["mode"].as_i64().unwrap() as i32).unwrap();
                    outcome(broker.open(Opening {
                        conversation_id: text(&step["conv"]),
                        turn_seq: step["turn"].as_i64().unwrap(),
                        model_id: text(&step["model"]),
                        model_name: text(&step["name"]),
                        mode,
                        latest_user_text: text(&step["text"]),
                        ..Opening::new(request)
                    }))
                }
                "subscribe" => match broker.subscribe(request) {
                    Ok(subscription) => {
                        // Keep the listener: dropping it would end its wake-ups.
                        std::mem::forget(subscription.signal);
                        json!([subscription.id, subscription.cursor, "<nil>"])
                    }
                    Err(error) => json!(["", 0, error.to_string()]),
                },
                "unsubscribe" => json!(broker.unsubscribe(request, text(&step["sub"]))),
                "publish" => outcome(broker.publish(
                    request,
                    Event {
                        end: step["end"].as_bool().unwrap(),
                        error_code: text(&step["code"]).into(),
                        ..Event::default()
                    },
                )),
                "publish_to_listener" => outcome(broker.publish_to_listener(
                    request,
                    Event {
                        error_code: text(&step["code"]).into(),
                        ..Event::default()
                    },
                )),
                "read" => {
                    let cursor = step["cursor"].as_i64().unwrap().max(0) as usize;
                    match broker.read(request, cursor) {
                        Ok(events) => {
                            let list: Vec<Value> = events
                                .iter()
                                .map(|event| json!([event.end, event.error_code]))
                                .collect();
                            json!([list, "<nil>"])
                        }
                        Err(error) => json!([[], error.to_string()]),
                    }
                }
                "complete" => {
                    outcome(broker.complete(request, text(&step["code"]), text(&step["message"])))
                }
                "fail" => {
                    outcome(broker.fail(request, text(&step["code"]), text(&step["message"])))
                }
                "fail_with" => outcome(broker.fail_with(
                    request,
                    Failure {
                        code: " c ".into(),
                        message: " m ".into(),
                        trace_id: " t ".into(),
                        app_error_code: " a ".into(),
                        disposition: " d ".into(),
                        retry_attempts: step["retry"].as_i64().unwrap(),
                    },
                )),
                "cancel" => outcome(broker.cancel(request, text(&step["message"]))),
                "remove_if_idle" => json!(broker.remove_if_idle(request)),
                "others" => sorted(broker.other_requests(text(&step["conv"]), text(&step["keep"]))),
                "active" => sorted(broker.active_requests()),
                "has_active" => json!(live.has_active_conversation(text(&step["conv"]), request)),
                "set" => {
                    let value = text(&step["value"]).to_owned();
                    let number = step["number"].as_u64().unwrap() as usize;
                    let what = text(&step["what"]).to_owned();
                    let counter = Arc::clone(&canceled);
                    let id = request.trim().to_owned();
                    json!(
                        broker
                            .with(request, |stream| match what.as_str() {
                                "status" => stream.status = status(&value),
                                "phase" => stream.phase = phase(&value),
                                "provider" => {
                                    stream.provider_active = true;
                                    stream.provider_cancel = Some(Box::new(move || {
                                        *counter.lock().unwrap().entry(id).or_default() += 1;
                                    }));
                                }
                                "start" => stream.backlog_start = number,
                                other => panic!("{other}"),
                            })
                            .is_some()
                    )
                }
                "tick" => {
                    // Let the timers that were just set start before time moves.
                    for _ in 0..8 {
                        tokio::task::yield_now().await;
                    }
                    tokio::time::advance(Duration::from_millis(150)).await;
                    for _ in 0..8 {
                        tokio::task::yield_now().await;
                    }
                    Value::Null
                }
                other => panic!("{other}"),
            };
            if step["op"] != "tick" {
                // A list Go has none of is null there.
                let expected = match &step["result"] {
                    Value::Null => json!([]),
                    other => other.clone(),
                };
                assert_eq!(result, expected, "{at}");
            }
            assert_eq!(
                Value::Array(removed.lock().unwrap().clone()),
                step["removed"],
                "{at}: removed"
            );
            // Go leaves the phase empty until something sets it; that is idle.
            let mut expected = step["state"].clone();
            for stream in expected.as_object_mut().unwrap().values_mut() {
                if stream["phase"] == "" {
                    stream["phase"] = "idle".into();
                }
            }
            assert_eq!(snapshot(&broker, &canceled), expected, "{at}");
        }
    }
    let _ = std::fs::remove_dir_all(history);
}

fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("cursor-broker-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    path
}

#[test]
fn a_session_answers_from_streams_conversations_and_channels() {
    let root = scratch("session");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    let live = cursor_backend::broker::LiveSession {
        broker: &broker,
        store: &store,
        channel_name: |model: &str| (model == "m1").then(|| "Channel One".to_owned()),
    };
    assert!(live.stream("r1").is_none());

    broker
        .open(Opening {
            conversation_id: " c1 ",
            turn_seq: 2,
            model_id: " m1 ",
            model_name: " M ",
            mode: AgentMode::Plan,
            latest_user_text: "hi",
            ..Opening::new("r1")
        })
        .unwrap();
    broker.with("r1", |stream| {
        stream.selected.thinking_effort = " high ".into();
        stream.selected.max_mode = true;
        stream.checkpoint_subagent_type = Some(" explore ".into());
    });
    let stream = live.stream(" r1 ").unwrap();
    assert_eq!(stream.conversation_id, "c1");
    assert_eq!(stream.model.model_id, "m1");
    assert_eq!(stream.model.model_name, "M");
    assert_eq!(stream.model.thinking_effort, "high");
    assert!(stream.model.max_mode);
    assert_eq!(stream.mode, AgentMode::Plan);
    assert_eq!(stream.subagent_type_name.as_deref(), Some("explore"));

    // The stream's own conversation does not count against itself, another
    // request's does.
    assert!(live.has_active_conversation("c1", "r1"));
    assert!(!live.has_active_conversation("c2", "r1"));
    assert!(!live.has_active_conversation(" ", "r1"));
    assert!(live.has_active_conversation("c1", "r2"));
    broker.complete("r1", "", "").unwrap();
    assert!(!live.has_active_conversation("c1", "r1"));

    assert!(live.saved_loop("c1").is_none());
    store
        .update_meta("c1", |conversation| {
            conversation.current_loop_status = "running".into();
            Ok(())
        })
        .unwrap();
    let saved = live.saved_loop(" c1 ").unwrap();
    assert_eq!(
        (saved.status.as_str(), saved.current_request_id.as_str()),
        ("running", "")
    );
    assert!(live.saved_loop("").is_none());

    assert_eq!(
        live.channel_model_name(" m1 ").as_deref(),
        Some("Channel One")
    );
    assert_eq!(live.channel_model_name("m2"), None);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_listener_is_woken_once_however_much_arrives() {
    let broker = Broker::new();
    let mut subscription = broker.subscribe("r1").unwrap();
    assert!(subscription.signal.try_recv().is_err());
    for code in ["a", "b", "c"] {
        broker
            .publish(
                "r1",
                Event {
                    error_code: code.into(),
                    ..Event::default()
                },
            )
            .unwrap();
    }
    assert!(subscription.signal.try_recv().is_ok());
    assert!(subscription.signal.try_recv().is_err());
    let events = broker.read("r1", subscription.cursor).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(broker.read("r1", 2).unwrap().len(), 1);
    assert!(broker.read("r1", 9).unwrap().is_empty());
}

#[tokio::test]
async fn ending_a_stream_stops_what_it_scheduled_and_only_cancel_stops_the_provider() {
    for (ending, stops_provider) in [("complete", false), ("fail", false), ("cancel", true)] {
        let broker = Broker::new();
        broker
            .open(Opening {
                conversation_id: "c",
                turn_seq: 1,
                model_id: "",
                model_name: "",
                mode: AgentMode::Agent,
                latest_user_text: "",
                ..Opening::new("r1")
            })
            .unwrap();
        let stopped = Arc::new(Mutex::new(Vec::<&str>::new()));
        let log = Arc::clone(&stopped);
        let provider = Arc::clone(&stopped);
        broker.with("r1", |stream| {
            stream.provider_active = true;
            stream.provider_cancel =
                Some(Box::new(move || provider.lock().unwrap().push("provider")));
            stream.timers.insert(
                "wait".into(),
                Box::new(move || log.lock().unwrap().push("timer")),
            );
        });
        match ending {
            "complete" => broker.complete("r1", "", "").unwrap(),
            "fail" => broker.fail("r1", "", "").unwrap(),
            _ => broker.cancel("r1", "").unwrap(),
        }
        let expected: &[&str] = if stops_provider {
            &["timer", "provider"]
        } else {
            &["timer"]
        };
        let mut stopped = stopped.lock().unwrap().clone();
        stopped.sort_by_key(|name| *name != "timer");
        assert_eq!(stopped, expected, "{ending}");
        let provider_active = broker.with("r1", |stream| stream.provider_active).unwrap();
        assert_eq!(provider_active, !stops_provider, "{ending}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_finished_stream_stays_for_a_client_that_comes_back() {
    let broker = Broker::with_retention(Duration::from_secs(30));
    broker
        .open(Opening {
            conversation_id: "c",
            turn_seq: 1,
            model_id: "",
            model_name: "",
            mode: AgentMode::Agent,
            latest_user_text: "",
            ..Opening::new("r1")
        })
        .unwrap();
    let subscription = broker.subscribe("r1").unwrap();
    broker.complete("r1", "", "").unwrap();
    let wait = |seconds| async move {
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(seconds)).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    };
    wait(60).await;
    assert!(broker.contains("r1"), "someone is still listening");

    assert_eq!(broker.unsubscribe("r1", &subscription.id), 0);
    wait(20).await;
    let again = broker.subscribe("r1").unwrap();
    wait(60).await;
    assert!(
        broker.contains("r1"),
        "the timer was stopped by the new listener"
    );

    broker.unsubscribe("r1", &again.id);
    wait(29).await;
    assert!(broker.contains("r1"));
    wait(2).await;
    assert!(!broker.contains("r1"));
}

#[test]
fn only_an_active_mode_opens_a_stream() {
    let broker = Broker::new();
    for mode in [AgentMode::Unspecified, AgentMode::Triage, AgentMode::Custom] {
        let error = broker
            .open(Opening {
                conversation_id: "c",
                turn_seq: 1,
                mode,
                ..Opening::new("r1")
            })
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("unsupported active mode: {}", mode.as_str_name())
        );
    }
    assert!(!broker.contains("r1"));
    // No request, nothing to open; and no complaint.
    broker
        .open(Opening {
            conversation_id: "c",
            turn_seq: 1,
            model_id: "",
            model_name: "",
            mode: AgentMode::Unspecified,
            latest_user_text: "",
            ..Opening::new(" ")
        })
        .unwrap();
}

fn event(code: &str) -> Event {
    Event {
        error_code: code.into(),
        ..Event::default()
    }
}

#[test]
fn a_late_listener_starts_where_the_backlog_says_unless_that_is_past_its_end() {
    let broker = Broker::new();
    broker
        .open(Opening {
            conversation_id: "c",
            turn_seq: 1,
            model_id: "",
            model_name: "",
            mode: AgentMode::Agent,
            latest_user_text: "",
            ..Opening::new("r1")
        })
        .unwrap();
    broker.publish("r1", event("a")).unwrap();
    broker.publish("r1", event("b")).unwrap();
    for (start, expected) in [(0, 0), (1, 1), (2, 2), (3, 0), (9, 0)] {
        broker.with("r1", |stream| stream.backlog_start = start);
        assert_eq!(broker.subscribe("r1").unwrap().cursor, expected, "{start}");
    }
}

#[test]
fn a_listener_is_found_by_the_id_it_was_given_however_spaced() {
    let broker = Broker::new();
    let first = broker.subscribe("r1").unwrap();
    let second = broker.subscribe(" r1 ").unwrap();
    assert_eq!((first.id.as_str(), second.id.as_str()), ("sub-1", "sub-2"));
    assert_eq!(broker.unsubscribe("r1", &format!(" {} ", first.id)), 1);
    assert_eq!(broker.unsubscribe("nobody", "sub-2"), 0);
    assert_eq!(broker.unsubscribe("r1", "sub-9"), 1);
}

#[test]
fn a_turn_that_is_over_is_over_whatever_the_stream_status_says() {
    let broker = Broker::new();
    broker
        .open(Opening {
            conversation_id: "c1",
            turn_seq: 1,
            model_id: "",
            model_name: "",
            mode: AgentMode::Agent,
            latest_user_text: "",
            ..Opening::new("r1")
        })
        .unwrap();
    let _listener = broker.subscribe("r1").unwrap();
    broker.with("r1", |stream| stream.status = Status::Streaming);
    assert_eq!(broker.other_requests("c1", "r2"), ["r1"]);
    assert_eq!(broker.active_requests(), ["r1"]);
    assert!(broker.publish_to_listener("r1", event("x")).is_ok());

    broker.with("r1", |stream| stream.phase = Phase::Canceled);
    assert!(broker.other_requests("c1", "r2").is_empty());
    assert!(broker.active_requests().is_empty());
    assert_eq!(
        broker.publish_to_listener("r1", event("x")),
        Err(BrokerError::Terminal("r1".into()))
    );
}

#[tokio::test]
async fn a_placeholder_that_has_something_to_it_is_kept() {
    for (what, keeps) in [
        ("nothing", false),
        ("provider", true),
        ("backlog", true),
        ("conversation", true),
    ] {
        let broker = Broker::new();
        broker
            .open(Opening {
                conversation_id: "",
                turn_seq: 0,
                model_id: "",
                model_name: "",
                mode: AgentMode::Agent,
                latest_user_text: "",
                ..Opening::new("r1")
            })
            .unwrap();
        match what {
            "provider" => {
                broker.with("r1", |stream| stream.provider_active = true);
            }
            "backlog" => broker.publish("r1", event("x")).unwrap(),
            "conversation" => broker
                .open(Opening {
                    conversation_id: "c",
                    turn_seq: 0,
                    model_id: "",
                    model_name: "",
                    mode: AgentMode::Agent,
                    latest_user_text: "",
                    ..Opening::new("r1")
                })
                .unwrap(),
            _ => {}
        }
        assert_eq!(broker.remove_if_idle("r1"), !keeps, "{what}");
        assert_eq!(broker.contains("r1"), keeps, "{what}");
    }
}

#[test]
fn only_a_missing_stream_at_cancel_is_the_quiet_kind_of_error() {
    let broker = Broker::new();
    assert!(broker.cancel("r1", "").unwrap_err().is_not_active());
    assert!(!broker.complete("r1", "", "").unwrap_err().is_not_active());
    assert!(
        !broker
            .publish("r1", event("x"))
            .unwrap_err()
            .is_not_active()
    );
}

/// Outside a runtime the stream is dropped by a thread. A timer that was
/// replaced must not drop it early.
#[test]
fn a_timer_that_was_replaced_does_not_drop_the_stream() {
    let broker = Broker::with_retention(Duration::from_millis(400));
    broker
        .open(Opening {
            conversation_id: "c",
            turn_seq: 1,
            model_id: "",
            model_name: "",
            mode: AgentMode::Agent,
            latest_user_text: "",
            ..Opening::new("r1")
        })
        .unwrap();
    broker.fail("r1", "", "").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let listener = broker.subscribe("r1").unwrap();
    broker.unsubscribe("r1", &listener.id);
    // The first timer ran out at 400 ms, the second runs out at 500.
    std::thread::sleep(Duration::from_millis(350));
    assert!(broker.contains("r1"));
    std::thread::sleep(Duration::from_millis(400));
    assert!(!broker.contains("r1"));
}

#[tokio::test(start_paused = true)]
async fn a_finished_stream_that_is_reopened_forgets_its_end() {
    let broker = Broker::with_retention(Duration::from_secs(30));
    broker
        .open(Opening {
            conversation_id: "c",
            ..Opening::new("r1")
        })
        .unwrap();
    assert!(
        !broker.reopen("r1"),
        "a stream that is not over stays as it is"
    );
    assert!(!broker.reopen("nobody"));

    let log = Arc::new(Mutex::new(Vec::<&str>::new()));
    let (timer, provider) = (Arc::clone(&log), Arc::clone(&log));
    let late = Arc::clone(&log);
    broker.with("r1", |stream| {
        stream.timers.insert(
            "t".into(),
            Box::new(move || timer.lock().unwrap().push("timer")),
        );
    });
    broker.publish("r1", event("said")).unwrap();
    broker.complete("r1", "", "").unwrap();
    // The stream is over, but the answer of a provider call it still had
    // would be told to stop when it is reopened.
    broker.with("r1", |stream| {
        stream.timers.insert(
            "late".into(),
            Box::new(move || late.lock().unwrap().push("late")),
        );
        stream.provider_active = true;
        stream.provider_cancel = Some(Box::new(move || provider.lock().unwrap().push("provider")));
    });
    assert!(broker.reopen("r1"));
    let mut stopped = log.lock().unwrap().clone();
    stopped.sort_unstable();
    assert_eq!(stopped, ["late", "provider", "timer"]);
    broker
        .with("r1", |stream| {
            assert_eq!(
                (stream.status, stream.phase),
                (Status::Created, Phase::Idle)
            );
            assert!(!stream.provider_active);
            assert_eq!((stream.provider_token, stream.compaction_token), (1, 1));
            assert_eq!(stream.backlog_start, stream.backlog.len());
            assert_eq!(stream.backlog.len(), 2);
        })
        .unwrap();

    // The timer that would have dropped it is gone.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(60)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(broker.contains("r1"));
}

#[test]
fn the_watchdog_stays_only_while_the_turn_waits_for_the_client() {
    let broker = Broker::new();
    broker.open(Opening::new("r1")).unwrap();
    let stopped = Arc::new(Mutex::new(0));
    let arm = || {
        let stopped = Arc::clone(&stopped);
        broker.with("r1", |stream| {
            stream.timers.insert(
                cursor_backend::broker::TURN_STALE_TIMER.into(),
                Box::new(move || *stopped.lock().unwrap() += 1),
            );
        });
    };
    arm();
    broker.set_phase("r1", Phase::WaitingExternal);
    assert_eq!(*stopped.lock().unwrap(), 0);
    broker.set_phase("r1", Phase::ProviderRunning);
    assert_eq!(*stopped.lock().unwrap(), 1);
    assert_eq!(broker.with("r1", |stream| stream.timers.len()), Some(0));
    broker.set_phase("nobody", Phase::Failed);
}
