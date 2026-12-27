//! The end of a delegated batch, told to the stream (Go
//! `handleDelegationResult`): the aggregate's answer is written as the Task
//! call's result, the client is shown the finished card, and the turn goes
//! on. The dispatch half — what opens such an exec — is the multitask
//! unit's, so the fixtures here seed it directly.

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::bridge::PendingExec;
use cursor_backend::broker::{Broker, Opening};
use cursor_backend::history::ConversationFileStore;
use cursor_backend::runtime::Runtime;
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, ProviderStart, StreamDriver};
use cursor_backend::stream_handler::{DelegationResult, Requests, StreamCommand, StreamHandler};
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::{AgentMode, kv_server_message};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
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

/// A stream mid-turn whose delegated batch is still out. The dispatch that
/// opens such an exec is the multitask unit's; the seeding here is what it
/// would have left behind.
fn rig(name: &str) -> Rig {
    let root = temp_root(name);
    let store = Arc::new(ConversationFileStore::new(&root));
    let broker = Broker::new();
    broker
        .open(Opening {
            request_id: "r1",
            conversation_id: "conv1",
            turn_seq: 1,
            model_id: "m",
            model_name: "M",
            mode: AgentMode::Agent,
            latest_user_text: "hi",
        })
        .unwrap();
    let requests = Arc::new(Mutex::new(Requests::default()));
    // The turn the batch belongs to has its history, as a real one would.
    let message = cursor_proto::agent::v1::UserMessage {
        text: "hi".into(),
        ..Default::default()
    };
    let payload = cursor_proto::to_json(&message).unwrap().to_string();
    store
        .append(
            "conv1",
            vec![cursor_backend::history::HistoryEntry {
                turn_seq: 1,
                request_id: "r1".into(),
                role: "user".into(),
                kind: "user_message".into(),
                payload: serde_json::value::RawValue::from_string(payload).ok(),
                ..Default::default()
            }],
        )
        .unwrap();
    let mut runtime: Runtime<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Runtime::default();
    // The pass that dispatched the batch ended waiting for it: the state a
    // real dispatch leaves behind, so the answered aggregate reconciles
    // into a resume.
    runtime
        .control
        .remember_completion(cursor_backend::turn::PendingCompletion {
            conversation_id: "conv1".into(),
            request_id: "r1".into(),
            turn_seq: 1,
            model_call_id: "mc1".into(),
            provider_pass: 1,
            usage: cursor_backend::turn::Usage::default(),
            disposition: cursor_backend::turn::Disposition::ResumeAfterExternal,
        });
    runtime.bridges.execs.insert(
        "agg-1".to_owned(),
        PendingExec {
            message_id: 7,
            exec_id: "agg-1".into(),
            tool_call_id: "c1".into(),
            arguments: r#"{"tasks":[{"id":"t1","prompt":"do a thing"}]}"#.into(),
            kind: "delegation_aggregate",
            opened_at: Some(std::time::SystemTime::now()),
            stdout: String::new(),
            stderr: String::new(),
            provider_pass: 1,
            model_call_id: "mc1".into(),
            reasoning_content: String::new(),
            reasoning_signature: String::new(),
            reasoning_signature_source: String::new(),
            stream_state: String::new(),
        },
    );
    let handler = StreamHandler {
        request_id: "r1".into(),
        store: store.clone(),
        broker: broker.clone(),
        runtime,
        checkpoint_initialized: true,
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

fn server_events(rig: &Rig) -> Vec<ServerMessage> {
    rig.broker
        .with("r1", |s| {
            s.backlog
                .iter()
                .filter_map(|event| event.message.as_ref()?.message.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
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

fn result(payload: &str) -> StreamCommand {
    StreamCommand::DelegationResult(Box::new(DelegationResult {
        exec_id: "agg-1".into(),
        aggregate_id: "agg-1".into(),
        tool_call_id: "c1".into(),
        payload: payload.into(),
    }))
}

#[tokio::test]
async fn a_delegated_batchs_result_is_written_and_the_turn_goes_on() {
    let rig = rig("stream-delegation-result");
    let payload = r#"{"aggregate_id":"agg-1","status":"completed","succeeded":1,"failed":0,"canceled":0,"tasks":[{"task_id":"t1","status":"completed","output":"done"}]}"#;

    rig.actor.post_wait(result(payload)).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    answer_blob_writes(&rig, 0);
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result_entry = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the aggregate's answer is the Task call's result");
    let result_payload: serde_json::Value =
        serde_json::from_str(result_entry.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(result_payload["tool_call_id"], "c1");
    assert!(
        result_payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("\"status\":\"completed\""),
        "payload: {result_payload}"
    );

    // The client is shown the finished card: the completed call carries the
    // task's result, or the client would show it as cancelled (Go
    // `buildDelegationCompletedTaskToolCall`).
    let events = server_events(&rig);
    let completed = events
        .iter()
        .find_map(|event| match event {
            ServerMessage::InteractionUpdate(update) => match &update.message {
                Some(cursor_proto::agent::v1::interaction_update::Message::ToolCallCompleted(
                    completed,
                )) => Some(completed.clone()),
                _ => None,
            },
            _ => None,
        })
        .expect("a tool_call_completed is published");
    assert_eq!(completed.call_id, "c1");
    let call = completed.tool_call.expect("the completed call is carried");
    let task = match call.tool {
        Some(cursor_proto::agent::v1::tool_call::Tool::TaskToolCall(task)) => task,
        other => panic!("a task call, not {other:?}"),
    };
    assert!(
        task.result
            .and_then(|result| result.result)
            .is_some_and(|outcome| matches!(
                outcome,
                cursor_proto::agent::v1::task_result::Result::Success(_)
            )),
        "a completed batch is a success, not a cancellation"
    );

    // Everything answered: the provider is asked to go on.
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_empty_result_is_a_failure_the_model_is_told() {
    let rig = rig("stream-delegation-empty");

    rig.actor.post_wait(result("")).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result_entry = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("even an empty answer is written");
    let payload: serde_json::Value =
        serde_json::from_str(result_entry.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("empty delegation result"),
        "payload: {payload}"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_result_for_an_aggregate_nobody_asked_for_is_ignored() {
    let rig = rig("stream-delegation-unknown");

    rig.actor
        .post_wait(StreamCommand::DelegationResult(Box::new(
            DelegationResult {
                exec_id: "agg-nobody".into(),
                aggregate_id: "agg-nobody".into(),
                tool_call_id: "cX".into(),
                payload: "{}".into(),
            },
        )))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "nothing is written for an unknown aggregate"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_result_naming_another_aggregate_is_ignored() {
    let rig = rig("stream-delegation-mismatch");

    rig.actor
        .post_wait(StreamCommand::DelegationResult(Box::new(
            DelegationResult {
                exec_id: "agg-1".into(),
                aggregate_id: "agg-2".into(),
                tool_call_id: "c1".into(),
                payload: "{}".into(),
            },
        )))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result"),
        "a mismatched aggregate id is not the exec's answer"
    );
    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert!(!status.is_terminal());
    let _ = std::fs::remove_dir_all(&rig.root);
}
