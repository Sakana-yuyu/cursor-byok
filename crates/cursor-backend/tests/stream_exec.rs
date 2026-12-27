//! The tool loop end to end: a provider pass that asks for a tool opens an
//! exec bridge for the client; the client's answer is recorded in the
//! history and, everything answered, the provider is asked to go on (Go
//! `handleToolInvocation` and `handleExecResult`).

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::{Broker, Phase, Status};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::provider_event::ProviderEvent;
use cursor_backend::runtime::Runtime;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::TurnPlan;
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, ProviderStart, StreamDriver};
use cursor_backend::stream_handler::{Requests, StreamCommand, StreamHandler};
use cursor_backend::turn::Usage;
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::exec_client_message::Message as Answer;
use cursor_proto::agent::v1::{
    self as agent, AgentMode, ExecClientMessage, interaction_update, kv_server_message,
};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan() -> TurnPlan {
    let message = cursor_proto::agent::v1::UserMessage {
        text: "hi".into(),
        ..Default::default()
    };
    let payload = cursor_proto::to_json(&message).unwrap().to_string();
    TurnPlan {
        request_id: "r1".into(),
        conversation_id: "conv1".into(),
        turn_seq: 1,
        model_id: "m".into(),
        model_name: "M".into(),
        mode: AgentMode::Agent,
        latest_user_text: "hi".into(),
        prewarm: false,
        reuse_active: false,
        persist: Persist::Save,
        conversation: None,
        entries: vec![HistoryEntry {
            turn_seq: 1,
            request_id: "r1".into(),
            role: "user".into(),
            kind: "user_message".into(),
            payload: serde_json::value::RawValue::from_string(payload).ok(),
            ..HistoryEntry::default()
        }],
        rewind_prefix: Vec::new(),
        normalized_transcripts_folder: String::new(),
        client_turn_count: None,
    }
}

#[derive(Default)]
struct FakeProvider {
    starts: Mutex<Vec<ProviderStart>>,
}

impl ProviderLauncher for FakeProvider {
    fn start(&self, start: ProviderStart) {
        self.starts.lock().unwrap().push(start);
    }
}

struct Rig {
    root: std::path::PathBuf,
    actor: Actor<StreamCommand, String>,
    requests: Arc<Mutex<Requests>>,
    broker: Broker,
    store: Arc<ConversationFileStore>,
    provider: Arc<FakeProvider>,
    driver: StreamDriver<Arc<FakeProvider>>,
}

fn rig(name: &str) -> Rig {
    let root = temp_root(name);
    let store = Arc::new(ConversationFileStore::new(&root));
    let broker = Broker::new();
    let requests = Arc::new(Mutex::new(Requests::default()));
    let handler = StreamHandler {
        request_id: "r1".into(),
        store: store.clone(),
        broker: broker.clone(),
        runtime: Runtime::default(),
        checkpoint_initialized: false,
        requests: requests.clone(),
        compiler: cursor_backend::prompt_compile::DefaultCompiler {
            today: String::new(),
            sections: Default::default(),
        },
        delegation: None,
    };
    let actor = Actor::spawn(handler);
    let provider = Arc::new(FakeProvider::default());
    let driver = StreamDriver::new(
        "r1",
        store.clone(),
        Arc::new(UsageStore::new(root.to_str().unwrap())),
        broker.clone(),
        provider.clone(),
        DriverConfig::default(),
    );
    Rig {
        root,
        actor,
        requests,
        broker,
        store,
        provider,
        driver,
    }
}

async fn run_and_drive(rig: &Rig) {
    rig.actor
        .post_wait(StreamCommand::Run(Box::new(plan())))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
}

fn server_events(rig: &Rig) -> Vec<ServerMessage> {
    rig.broker
        .read("r1", 0)
        .unwrap()
        .into_iter()
        .filter_map(|event| event.message.and_then(|message| message.message))
        .collect()
}

fn answer_blob_writes(rig: &Rig, before: usize) -> usize {
    let events = server_events(rig);
    let mut answered = 0;
    for event in &events[before..] {
        if let ServerMessage::KvServerMessage(kv) = event
            && matches!(kv.message, Some(kv_server_message::Message::SetBlobArgs(_)))
        {
            rig.driver.answer_blob(kv.id, None).unwrap();
            answered += 1;
        }
    }
    answered
}

fn read_invocation() -> cursor_backend::provider_event::ToolInvocation {
    cursor_backend::provider_event::ToolInvocation {
        call_id: "c1".into(),
        tool_name: "Read".into(),
        args_json: r#"{"path":"a.txt"}"#.into(),
        provider_item_id: String::new(),
        provider_call_id: String::new(),
        provider_status: String::new(),
    }
}

fn read_answer(exec_id: &str, message_id: u32, content: &str) -> ExecClientMessage {
    ExecClientMessage {
        id: message_id,
        exec_id: exec_id.into(),
        message: Some(Answer::ReadResult(agent::ReadResult {
            result: Some(agent::read_result::Result::Success(agent::ReadSuccess {
                path: "a.txt".into(),
                total_lines: 1,
                output: Some(agent::read_success::Output::Content(content.into())),
                ..Default::default()
            })),
        })),
        ..Default::default()
    }
}

/// Finds the first exec instruction the client was sent and its position.
fn exec_position(events: &[ServerMessage]) -> Option<(usize, u32, String)> {
    events.iter().enumerate().find_map(|(index, event)| {
        if let ServerMessage::ExecServerMessage(exec) = event {
            Some((index, exec.id, exec.exec_id.clone()))
        } else {
            None
        }
    })
}

fn started_position(events: &[ServerMessage]) -> Option<usize> {
    events.iter().position(|event| {
        matches!(event, ServerMessage::InteractionUpdate(update) if update
            .message
            .as_ref()
            .is_some_and(|message| matches!(message, interaction_update::Message::ToolCallStarted(_))))
    })
}

fn completed_position(events: &[ServerMessage]) -> Option<usize> {
    events.iter().position(|event| {
        matches!(event, ServerMessage::InteractionUpdate(update) if update
            .message
            .as_ref()
            .is_some_and(|message| matches!(message, interaction_update::Message::ToolCallCompleted(_))))
    })
}

fn checkpoint_positions(events: &[ServerMessage]) -> Vec<usize> {
    events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            matches!(event, ServerMessage::ConversationCheckpointUpdate(_)).then_some(index)
        })
        .collect()
}

#[tokio::test]
async fn a_read_call_is_dispatched_buffered_and_its_result_resumes_the_turn() {
    let rig = rig("stream-exec-read");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let before = server_events(&rig).len();

    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::ToolInvocation(read_invocation()))
        .await
        .unwrap();

    // Read is a buffered dispatch: the exec instruction goes first, then the
    // started card (Go `exec_then_started_then_checkpoint`), so the client
    // does not time a call whose arguments are still settling.
    let events = server_events(&rig);
    let (exec_index, message_id, exec_id) =
        exec_position(&events).expect("an exec instruction is published");
    let started = started_position(&events).expect("a started card is published");
    assert!(exec_index < started, "events: {events:?}");

    // The call is written to the history before it is dispatched.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let call = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_call")
        .expect("a tool_call entry is written");
    let payload: serde_json::Value =
        serde_json::from_str(call.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["tool_call_id"], "c1");
    assert_eq!(payload["tool_name"], "Read");
    assert_eq!(call.tool_call_id, "c1");

    // The pass ends waiting for the client; no second pass begins.
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "tool_use".into(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 2,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 1);
    assert_eq!(
        rig.broker.with("r1", |s| s.phase),
        Some(Phase::WaitingExternal)
    );
    // A Read is not a persisted tool and the estimated prompt breakdown
    // dominates the token details, so the checkpoint bytes are unchanged
    // and Go's duplicate-hash skip means none is published here.
    let events = server_events(&rig);
    assert_eq!(checkpoint_positions(&events).len(), 1, "events: {events:?}");
    let _ = before;

    // The client answers the read. Its result is written to the history and,
    // nothing left to wait for, the provider is resumed.
    rig.actor
        .post_wait(StreamCommand::ExecResult(Box::new(read_answer(
            &exec_id,
            message_id,
            "file-body",
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("a tool_result entry is written");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["tool_call_id"], "c1");
    assert_eq!(payload["tool_name"], "Read");
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("file-body"),
        "payload: {payload}"
    );

    // The completed card is published for the client, then the checkpoint of
    // the result, and the provider goes again.
    let events = server_events(&rig);
    assert!(completed_position(&events).is_some(), "events: {events:?}");
    {
        let starts = rig.provider.starts.lock().unwrap();
        assert_eq!(starts.len(), 2, "the provider is resumed");
        assert_eq!(starts[1].token, 2);
    }

    // The second pass answers plainly and the turn completes.
    let start = rig.provider.starts.lock().unwrap()[1].clone();
    start
        .emit(ProviderEvent::TextDelta("done reading".into()))
        .await
        .unwrap();
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "stop".into(),
            usage: Usage {
                input_tokens: 5,
                output_tokens: 1,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    let before_end = server_events(&rig).len();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    // The assistant text is a persisted step: its blob is written and the
    // completion checkpoint waits for the client to confirm it.
    assert!(answer_blob_writes(&rig, before_end) >= 1);
    assert_eq!(rig.broker.with("r1", |s| s.status), Some(Status::Completed));
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let kinds: Vec<&str> = loaded
        .entries
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "user_message",
            "tool_call",
            "metadata",
            "tool_result",
            "assistant_text",
            "metadata"
        ],
        "kinds: {kinds:?}"
    );

    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_result_for_an_exec_nobody_asked_for_is_an_error() {
    let rig = rig("stream-exec-missing");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    let answer = read_answer("exec-nothing", 77, "x");
    let result = rig
        .actor
        .post_wait(StreamCommand::ExecResult(Box::new(answer)))
        .await;
    let Err(cursor_backend::actor::PostError::Failed(error)) = result else {
        panic!("the answer is refused: {result:?}");
    };
    assert!(error.contains("pending exec not found"), "error: {error}");

    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_second_result_for_a_completed_exec_is_ignored() {
    let rig = rig("stream-exec-twice");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::ToolInvocation(read_invocation()))
        .await
        .unwrap();
    let events = server_events(&rig);
    let (_, message_id, exec_id) = exec_position(&events).unwrap();

    rig.actor
        .post_wait(StreamCommand::ExecResult(Box::new(read_answer(
            &exec_id,
            message_id,
            "file-body",
        ))))
        .await
        .unwrap();
    // The same answer again (a reconnecting client may resend it) is ignored
    // without an error, and no second tool_result is written.
    rig.actor
        .post_wait(StreamCommand::ExecResult(Box::new(read_answer(
            &exec_id,
            message_id,
            "file-body",
        ))))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let results = loaded
        .entries
        .iter()
        .filter(|entry| entry.kind == "tool_result")
        .count();
    assert_eq!(results, 1);

    let _ = std::fs::remove_dir_all(&rig.root);
}

use cursor_proto::agent::v1::exec_client_control_message::Message as ControlMessage;

fn throw_control(id: u32, error: &str) -> agent::ExecClientControlMessage {
    agent::ExecClientControlMessage {
        message: Some(ControlMessage::Throw(agent::ExecClientThrow {
            id,
            error: error.into(),
            ..Default::default()
        })),
    }
}

fn close_control(id: u32) -> agent::ExecClientControlMessage {
    agent::ExecClientControlMessage {
        message: Some(ControlMessage::StreamClose(agent::ExecClientStreamClose {
            id,
        })),
    }
}

/// Runs the first pass into a waiting Read exec and returns the instruction
/// the client was sent.
async fn open_read_exec(rig: &Rig) -> (u32, String) {
    run_and_drive(rig).await;
    assert!(answer_blob_writes(rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::ToolInvocation(read_invocation()))
        .await
        .unwrap();
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "tool_use".into(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 2,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    let events = server_events(rig);
    let (_, message_id, exec_id) = exec_position(&events).expect("a read exec is dispatched");
    (message_id, exec_id)
}

#[tokio::test]
async fn a_throw_for_a_pending_exec_terminates_it_with_the_error_as_its_result() {
    let rig = rig("stream-exec-throw");
    let (message_id, _) = open_read_exec(&rig).await;

    rig.actor
        .post_wait(StreamCommand::ExecControl(Box::new(throw_control(
            message_id,
            "reading blew up",
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // The throw is the tool's result (Go `ApplyExecClientControl`: the
    // terminal payload), and a tool_control metadata entry records it.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the throw writes the tool result");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("exec throw: reading blew up"),
        "payload: {payload}"
    );
    let control = loaded
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "metadata"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("tool_control"))
        })
        .expect("a tool_control metadata entry follows");
    let control_payload: serde_json::Value =
        serde_json::from_str(control.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(control_payload["value"]["tool_call_id"], "c1");

    // The finished card is published and the provider is resumed.
    let events = server_events(&rig);
    assert!(completed_position(&events).is_some(), "events: {events:?}");
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_heartbeat_or_close_for_an_unknown_exec_is_noise() {
    let rig = rig("stream-exec-control-noise");
    run_and_drive(&rig).await;

    rig.actor
        .post_wait(StreamCommand::ExecControl(Box::new(
            agent::ExecClientControlMessage {
                message: Some(ControlMessage::Heartbeat(agent::ExecClientHeartbeat {
                    id: 77,
                })),
            },
        )))
        .await
        .unwrap();
    rig.actor
        .post_wait(StreamCommand::ExecControl(Box::new(
            agent::ExecClientControlMessage {
                message: Some(ControlMessage::StreamClose(agent::ExecClientStreamClose {
                    id: 77,
                })),
            },
        )))
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_throw_for_an_unknown_exec_is_an_error() {
    let rig = rig("stream-exec-throw-missing");
    run_and_drive(&rig).await;

    let result = rig
        .actor
        .post_wait(StreamCommand::ExecControl(Box::new(throw_control(
            99, "boom",
        ))))
        .await;
    let Err(cursor_backend::actor::PostError::Failed(error)) = result else {
        panic!("the throw is refused: {result:?}");
    };
    assert!(error.contains("pending exec not found"), "error: {error}");
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_exec_that_never_answers_is_recovered_when_its_watchdog_fires() {
    let rig = rig("stream-exec-watchdog");
    let (message_id, exec_id) = open_read_exec(&rig).await;
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 1);

    // The answer never comes; the watchdog answers for the client (Go
    // `recoverStaleExecWithoutTerminal`).
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "exec_watchdog".into(),
            exec_id: exec_id.clone(),
            message_id,
            reason: "exec_watchdog_timeout".into(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the watchdog writes the tool result");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    let text = payload["result_text"].as_str().unwrap_or_default();
    assert!(
        text.contains("\"status\":\"timeout\""),
        "payload: {payload}"
    );
    assert!(text.contains("exec watchdog"), "payload: {payload}");
    let recovery = loaded
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "metadata"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("exec_watchdog_recovery"))
        })
        .expect("a watchdog recovery metadata entry follows");
    let recovery_payload: serde_json::Value =
        serde_json::from_str(recovery.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(recovery_payload["value"]["tool_call_id"], "c1");
    assert_eq!(recovery_payload["value"]["exec_id"], exec_id.as_str());
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_stale_timer_for_an_answered_exec_is_noise() {
    let rig = rig("stream-exec-watchdog-late");
    let (message_id, exec_id) = open_read_exec(&rig).await;
    rig.actor
        .post_wait(StreamCommand::ExecResult(Box::new(read_answer(
            &exec_id, message_id, "content",
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    let results_before = rig
        .store
        .load("conv1")
        .unwrap()
        .unwrap()
        .entries
        .iter()
        .filter(|entry| entry.kind == "tool_result")
        .count();

    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "exec_watchdog".into(),
            exec_id,
            message_id,
            reason: "exec_watchdog_timeout".into(),
        })
        .await
        .unwrap();
    let results_after = rig
        .store
        .load("conv1")
        .unwrap()
        .unwrap()
        .entries
        .iter()
        .filter(|entry| entry.kind == "tool_result")
        .count();
    assert_eq!(results_before, results_after);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_stuck_turn_is_given_grace_once_then_completed_by_force() {
    let rig = rig("stream-exec-turn-stale");
    let (message_id, exec_id) = open_read_exec(&rig).await;

    // The first time the watchdog goes off the turn is given grace: nothing
    // is recovered yet (Go `handleTurnStaleTimeout` phase one).
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "turn_stale".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "no synthetic result in the grace period"
    );

    // The second time the stuck exec is answered for and the turn goes on.
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "turn_stale".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the stuck exec is answered for");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("turn_stale_force_complete"),
        "payload: {payload}"
    );
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = message_id;
    let _ = exec_id;
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_turn_that_is_not_waiting_is_left_alone() {
    let rig = rig("stream-exec-turn-not-stale");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    // The provider is running its first pass, so the turn is not waiting.
    // Even two fires in a row — which would force-complete a turn whose
    // grace had begun — must leave it alone.
    for _ in 0..2 {
        rig.actor
            .post_wait(StreamCommand::TimerFired {
                kind: "turn_stale".into(),
                exec_id: String::new(),
                message_id: 0,
                reason: String::new(),
            })
            .await
            .unwrap();
    }
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "a turn with the provider running is never force-completed"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_non_streaming_exec_whose_transport_closed_is_recovered_by_the_timer() {
    let rig = rig("stream-exec-transport-closed");
    let (message_id, exec_id) = open_read_exec(&rig).await;

    // The client acks with a close before the result; nothing is answered
    // yet (Go `recoversOnStreamClose`).
    rig.actor
        .post_wait(StreamCommand::ExecControl(Box::new(close_control(
            message_id,
        ))))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "a close is not an answer"
    );

    // The recovery timer gives the exec its synthetic ending.
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "non_streaming_recovery".into(),
            exec_id: exec_id.clone(),
            message_id,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the recovery writes the tool result");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("transport closed before terminal result arrived"),
        "payload: {payload}"
    );
    let recovery = loaded
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "metadata"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("tool_transport_closed"))
        })
        .expect("a tool_transport_closed metadata entry follows");
    let recovery_payload: serde_json::Value =
        serde_json::from_str(recovery.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(recovery_payload["value"]["tool_call_id"], "c1");
    assert_eq!(recovery_payload["value"]["exec_id"], exec_id.as_str());
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_recovery_timer_for_an_exec_whose_transport_is_open_is_noise() {
    let rig = rig("stream-exec-transport-open");
    let (message_id, exec_id) = open_read_exec(&rig).await;

    // No close arrived: the timer must not touch the exec (Go checks the
    // state is transport_closed).
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "non_streaming_recovery".into(),
            exec_id,
            message_id,
            reason: String::new(),
        })
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "an open transport is not recovered"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_provider_retry_is_a_no_op_while_the_provider_runs() {
    let rig = rig("stream-exec-retry-active");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "provider_retry".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    assert_eq!(
        rig.provider.starts.lock().unwrap().len(),
        1,
        "no second pass is started while the first runs"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_provider_retry_is_a_no_op_while_execs_wait() {
    let rig = rig("stream-exec-retry-waiting");
    let _ = open_read_exec(&rig).await;

    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "provider_retry".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    assert_eq!(
        rig.provider.starts.lock().unwrap().len(),
        1,
        "the turn waits for the client, not for a retry"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}
