//! Does to the dispatcher what Go's dispatch was recorded doing, and compares
//! what each step returned, which runs started and how the streams and queues
//! looked after it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::broker::{Broker, Opening, Phase, Status};
use cursor_backend::dispatch::{Command, DispatchError, Dispatcher, Route};
use cursor_backend::inbound::{Intent, Kind, Selected};
use cursor_proto::agent::v1::{
    AgentMode, ExecClientControlMessage, InteractionResponse, KvClientMessage, UserMessage,
};
use serde_json::{Value, json};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn kind(name: &str) -> Kind {
    match name {
        "run" => Kind::Run,
        "metadata" => Kind::Metadata,
        "cancel" => Kind::Cancel {
            reason: String::new(),
        },
        "kv_result" => Kind::KvResult(KvClientMessage::default()),
        "exec_result" => Kind::ExecResult(Box::default()),
        "exec_control" => Kind::ExecControl(ExecClientControlMessage::default()),
        "interaction_result" => Kind::InteractionResult(InteractionResponse::default()),
        other => panic!("{other}"),
    }
}

fn intent(name: &str, spec: &Value) -> Intent {
    let message = text(&spec["text"]);
    Intent {
        kind: kind(name),
        request_id: text(&spec["request"]).into(),
        conversation_id: text(&spec["conv"]).into(),
        model: Selected {
            model_id: text(&spec["model"]).into(),
            model_name: text(&spec["name"]).into(),
            context_window_tokens: spec["ctx"].as_i64().unwrap() as i32,
            ..Selected::default()
        },
        mode: AgentMode::try_from(spec["mode"].as_i64().unwrap() as i32).unwrap(),
        force_new_turn: spec["force"].as_bool().unwrap(),
        has_explicit_mode: spec["explicit"].as_bool().unwrap(),
        starts_run: spec["starts"].as_bool().unwrap(),
        user_message: (!message.is_empty()).then(|| UserMessage {
            text: message.into(),
            ..Default::default()
        }),
        ..Intent::default()
    }
}

fn outcome(result: Result<(), cursor_backend::broker::BrokerError>) -> Value {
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
        other => panic!("{other}"),
    }
}

fn phase(name: &str) -> Phase {
    match name {
        "provider_running" => Phase::ProviderRunning,
        "completed" => Phase::Completed,
        "idle" => Phase::Idle,
        "waiting_external" => Phase::WaitingExternal,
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

fn command_name(command: Command) -> &'static str {
    match command {
        Command::Run => "run",
        Command::Cancel => "cancel",
        Command::Metadata => "metadata",
        Command::ExecResult => "exec_result",
        Command::ExecControl => "exec_control",
        Command::InteractionResult => "interaction_result",
    }
}

fn snapshot(
    dispatcher: &Dispatcher,
    broker: &Broker,
    started: &Mutex<Vec<String>>,
    canceled: &Mutex<HashMap<String, usize>>,
) -> Value {
    let mut queues = serde_json::Map::new();
    for conversation in ["c1", "c2"] {
        let queue = dispatcher.queue();
        queues.insert(
            conversation.into(),
            json!([queue.owner(conversation), queue.pending(conversation)]),
        );
    }
    let mut streams = serde_json::Map::new();
    for id in ["r1", "r2", "r3", "r4"] {
        let found = broker.with(id, |stream| {
            json!({
                "status": status_name(stream.status),
                "phase": phase_name(stream.phase),
                "conv": stream.conversation_id,
                "turn": stream.turn_seq,
                "model": stream.selected.model_id,
                "name": stream.selected.model_name,
                "mode": stream.mode as i32,
                "text": stream.latest_user_text,
                "provider": stream.provider_active,
                "start": stream.backlog_start,
                "backlog": stream.backlog.len(),
                "ptoken": stream.provider_token,
                "ctoken": stream.compaction_token,
                "canceled": canceled.lock().unwrap().get(id).copied().unwrap_or(0),
            })
        });
        if let Some(found) = found {
            streams.insert(id.into(), found);
        }
    }
    json!({
        "queues": queues,
        "streams": streams,
        "started": started.lock().unwrap().clone(),
    })
}

#[tokio::test(start_paused = true)]
async fn the_dispatcher_does_what_go_does() {
    let golden = include_str!("golden/dispatch.jsonl");
    for (scenario, line) in golden.lines().enumerate() {
        let steps: Vec<Value> = serde_json::from_str(line).unwrap();
        let broker = Broker::with_retention(Duration::from_millis(400));
        let dispatcher = Arc::new(Dispatcher::new(broker.clone()));
        let hook = Arc::clone(&dispatcher);
        broker.on_removed(move |stream| hook.removed(&stream));
        let started = Arc::new(Mutex::new(Vec::<String>::new()));
        let canceled = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let start_promoted = || {
            dispatcher.start_promoted(|run| {
                started.lock().unwrap().push(run.request_id.trim().into());
            });
        };
        for (number, step) in steps.iter().enumerate() {
            let at = format!("scenario {scenario}, step {number}, {}", step["op"]);
            let spec = &step["spec"];
            let request = text(&spec["request"]);
            let result: Value = match text(&step["op"]) {
                "run" => {
                    let outcome = dispatcher.dispatch(&intent("run", spec));
                    if matches!(outcome, Ok(Route::Run)) {
                        started.lock().unwrap().push(request.trim().into());
                    }
                    match outcome {
                        Ok(_) => json!("<nil>"),
                        Err(error) => json!(error.to_string()),
                    }
                }
                "route" => match dispatcher.dispatch(&intent(text(&step["kind"]), spec)) {
                    Ok(Route::Deliver(command)) => json!(["deliver", command_name(command)]),
                    Ok(Route::Dropped) => json!(["dropped", ""]),
                    Ok(other) => panic!("{at}: {other:?}"),
                    Err(error) => json!(["error", error.to_string()]),
                },
                "finish" => {
                    dispatcher.finish_turn(text(&spec["conv"]), request);
                    Value::Null
                }
                "cancel_queued" => {
                    let handled = dispatcher.cancel_queued(&intent("cancel", spec));
                    json!([handled, "<nil>"])
                }
                "complete" => outcome(broker.complete(request, "", "")),
                "fail" => outcome(broker.fail(request, "", "")),
                "cancel" => outcome(broker.cancel(request, "")),
                "set" => {
                    let value = text(&step["value"]).to_owned();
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
                                other => panic!("{other}"),
                            })
                            .is_some()
                    )
                }
                "remove_if_idle" => json!(broker.remove_if_idle(request)),
                "open" => {
                    let mode = AgentMode::try_from(spec["mode"].as_i64().unwrap() as i32).unwrap();
                    let opened = broker.open(Opening {
                        conversation_id: text(&spec["conv"]),
                        model_id: text(&spec["model"]),
                        model_name: text(&spec["name"]),
                        mode,
                        latest_user_text: text(&spec["text"]),
                        ..Opening::new(request)
                    });
                    json!(match opened {
                        Ok(()) => "<nil>".to_owned(),
                        Err(error) => error.to_string(),
                    })
                }
                "tick" => {
                    for _ in 0..8 {
                        tokio::task::yield_now().await;
                    }
                    tokio::time::advance(Duration::from_millis(600)).await;
                    for _ in 0..8 {
                        tokio::task::yield_now().await;
                    }
                    Value::Null
                }
                other => panic!("{other}"),
            };
            start_promoted();
            assert_eq!(result, step["result"], "{at}");
            assert_eq!(
                snapshot(&dispatcher, &broker, &started, &canceled),
                normalize(&step["state"]),
                "{at}"
            );
        }
    }
}

/// Go leaves the phase empty until something sets it; that is idle.
fn normalize(state: &Value) -> Value {
    let mut state = state.clone();
    for stream in state["streams"].as_object_mut().unwrap().values_mut() {
        if stream["phase"] == "" {
            stream["phase"] = "idle".into();
        }
    }
    state
}

#[test]
fn an_error_that_was_not_from_the_queue_names_what_failed() {
    let broker = Broker::new();
    let dispatcher = Dispatcher::new(broker);
    let mut run = intent(
        "run",
        &json!({"request": "r1", "conv": "c1", "model": "", "name": "", "mode": 5, "force": false,
                "explicit": false, "starts": false, "ctx": 0, "text": ""}),
    );
    run.mode = AgentMode::Triage;
    let error = dispatcher.dispatch(&run).unwrap_err();
    assert!(matches!(error, DispatchError::Start(_)));
    assert_eq!(
        error.to_string(),
        "start admitted run: unsupported active mode: AGENT_MODE_TRIAGE"
    );
}

fn run(request: &str, conversation: &str) -> Intent {
    intent(
        "run",
        &json!({"request": request, "conv": conversation, "model": "", "name": "", "mode": 1,
                "force": false, "explicit": false, "starts": false, "ctx": 0, "text": ""}),
    )
}

#[test]
fn a_run_starts_waits_or_is_taken_for_one_that_is_there() {
    let dispatcher = Dispatcher::new(Broker::new());
    assert_eq!(dispatcher.dispatch(&run("r1", "c1")).unwrap(), Route::Run);
    assert_eq!(
        dispatcher.dispatch(&run("r2", " c1 ")).unwrap(),
        Route::Queued {
            owner: "r1".into(),
            position: 1
        }
    );
    assert_eq!(
        dispatcher.dispatch(&run("r2", "c1")).unwrap(),
        Route::Duplicate { owner: "r1".into() }
    );
    // A run in another conversation does not wait.
    assert_eq!(dispatcher.dispatch(&run("r3", "c2")).unwrap(), Route::Run);
    // Neither does a message to a stream.
    let metadata = Intent {
        kind: Kind::Metadata,
        ..run("r1", "c1")
    };
    assert_eq!(
        dispatcher.dispatch(&metadata).unwrap(),
        Route::Deliver(Command::Metadata)
    );
}

#[test]
fn what_waits_is_the_run_but_not_the_result_of_a_tool() {
    let by_kind = [
        (Kind::Run, Command::Run, true),
        (Kind::Metadata, Command::Metadata, true),
        (Kind::KvResult(Default::default()), Command::Metadata, true),
        (Kind::Cancel { reason: "x".into() }, Command::Cancel, true),
        (
            Kind::ExecControl(Default::default()),
            Command::ExecControl,
            true,
        ),
        (Kind::ExecResult(Box::default()), Command::ExecResult, false),
        (
            Kind::InteractionResult(Default::default()),
            Command::InteractionResult,
            false,
        ),
    ];
    for (kind, command, waits) in by_kind {
        assert_eq!(Command::of(&kind), command);
        assert_eq!(command.waits(), waits, "{command:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_conversation_whose_owner_is_gone_is_freed_by_the_next_run() {
    let broker = Broker::with_retention(Duration::from_secs(1));
    let dispatcher = Dispatcher::new(broker.clone());
    // No hook: the queue is not told when the stream goes.
    dispatcher.dispatch(&run("r1", "c1")).unwrap();
    dispatcher.dispatch(&run("r2", "c1")).unwrap();
    broker.complete("r1", "", "").unwrap();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(!broker.contains("r1"));
    assert_eq!(dispatcher.queue().owner("c1"), "r1");

    let route = dispatcher.dispatch(&run("r3", "c1")).unwrap();
    assert_eq!(
        route,
        Route::Queued {
            owner: "r2".into(),
            position: 1
        }
    );
    let mut started = Vec::new();
    dispatcher.start_promoted(|run| started.push(run.request_id.clone()));
    assert_eq!(started, ["r2"]);
}

#[test]
fn a_run_that_cannot_start_ends_its_stream_and_frees_the_conversation() {
    let broker = Broker::new();
    let dispatcher = Dispatcher::new(broker.clone());
    dispatcher.dispatch(&run("r1", "c1")).unwrap();
    let mut waiting = run("r2", "c1");
    waiting.mode = AgentMode::Triage;
    assert!(matches!(
        dispatcher.dispatch(&waiting).unwrap(),
        Route::Queued { .. }
    ));
    // The stream of the waiting run is there, but the run itself cannot start.
    broker
        .open(Opening {
            conversation_id: "c1",
            ..Opening::new("r2")
        })
        .unwrap();
    dispatcher.finish_turn("c1", "r1");
    let mut started = Vec::new();
    dispatcher.start_promoted(|run| started.push(run.request_id.clone()));
    assert!(started.is_empty());

    let events = broker.read("r2", 0).unwrap();
    let last = events.last().unwrap();
    assert!(last.end);
    assert_eq!(last.error_code, "startup_error");
    assert_eq!(last.error_message, "[internal] Run startup failed");
    assert_eq!(dispatcher.queue().owner("c1"), "");
}
