//! Metadata messages from the client end to end: they are written to the
//! history, an explicit mode moves the turn and the conversation, and the
//! checkpoint is published again (Go `handleMetadataIntent`).

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::Broker;
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::runtime::Runtime;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::{RunRequest, TurnPlan};
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, StreamDriver};
use cursor_backend::stream_handler::{MetadataInput, Requests, StreamCommand, StreamHandler};
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::kv_server_message;
use cursor_proto::agent::v1::{self as agent, AgentMode};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan() -> TurnPlan {
    let message = agent::UserMessage {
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
    starts: Mutex<Vec<cursor_backend::stream_driver::ProviderStart>>,
}

impl ProviderLauncher for FakeProvider {
    fn start(&self, start: cursor_backend::stream_driver::ProviderStart) {
        self.starts.lock().unwrap().push(start);
    }
}

struct Rig {
    root: std::path::PathBuf,
    actor: Actor<StreamCommand, String>,
    requests: Arc<Mutex<Requests>>,
    broker: Broker,
    store: Arc<ConversationFileStore>,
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

fn metadata_payloads(rig: &Rig) -> Vec<serde_json::Value> {
    rig.store
        .load("conv1")
        .unwrap()
        .unwrap()
        .entries
        .iter()
        .filter(|entry| entry.kind == "metadata")
        .map(|entry| serde_json::from_str(entry.payload.as_ref().unwrap().get()).unwrap())
        .collect()
}

fn metadata(kind: &str) -> MetadataInput {
    MetadataInput {
        kind: kind.into(),
        ..MetadataInput::default()
    }
}

#[tokio::test]
async fn a_plain_metadata_message_is_written_to_the_history() {
    let rig = rig("stream-metadata-plain");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(StreamCommand::Metadata(Box::new(metadata("client_ready"))))
        .await
        .unwrap();

    let payloads = metadata_payloads(&rig);
    assert_eq!(payloads.len(), 1, "payloads: {payloads:?}");
    assert_eq!(
        payloads[0],
        serde_json::json!({"type": "metadata", "value": {"kind": "client_ready", "starts_run": false}})
    );
    // No mode was given: the checkpoint is not published again.
    assert!(rig.requests.lock().unwrap().run.is_empty());
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_explicit_mode_moves_the_turn_the_history_and_the_checkpoint() {
    let rig = rig("stream-metadata-mode");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(StreamCommand::Metadata(Box::new(MetadataInput {
            kind: "mode".into(),
            has_explicit_mode: true,
            mode: AgentMode::Plan,
            mode_source: "user".into(),
            ..MetadataInput::default()
        })))
        .await
        .unwrap();

    // The history gains the metadata note, the mode record, and the note
    // that tells the model (Go's entry order).
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let kinds: Vec<&str> = loaded
        .entries
        .iter()
        .skip(1)
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(kinds, ["metadata", "metadata", "prompt_context"]);
    let payloads = metadata_payloads(&rig);
    assert_eq!(payloads[1]["type"], "mode");
    assert_eq!(payloads[1]["value"]["mode"], "plan");
    assert_eq!(payloads[1]["value"]["explicit"], true);
    assert_eq!(payloads[1]["value"]["source"], "user");
    // The conversation file and the turn carry the mode.
    assert_eq!(loaded.mode, "plan");
    assert_eq!(rig.broker.with("r1", |s| s.mode), Some(AgentMode::Plan));
    // And the checkpoint is published again.
    assert_eq!(
        rig.requests.lock().unwrap().run,
        [RunRequest::PublishCheckpoint]
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn metadata_before_the_run_is_an_error_only_with_a_mode_or_a_run() {
    // A plain metadata message for a stream that never was is ignored.
    let plain = rig("stream-metadata-early-plain");
    plain
        .actor
        .post_wait(StreamCommand::Metadata(Box::new(metadata("client_ready"))))
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&plain.root);

    // One that carries a mode needs the stream. Each case is the first
    // command of its own actor: without a stream the actor's work is over
    // after one command, the way the dispatcher never feeds it more.
    let mode_rig = rig("stream-metadata-early-mode");
    let result = mode_rig
        .actor
        .post_wait(StreamCommand::Metadata(Box::new(MetadataInput {
            has_explicit_mode: true,
            mode: AgentMode::Plan,
            ..MetadataInput::default()
        })))
        .await;
    let Err(cursor_backend::actor::PostError::Failed(error)) = result else {
        panic!("the mode is refused: {result:?}");
    };
    assert!(
        error.contains("metadata intent requires active request context"),
        "error: {error}"
    );
    let _ = std::fs::remove_dir_all(&mode_rig.root);

    let run_rig = rig("stream-metadata-early-run");
    let result = run_rig
        .actor
        .post_wait(StreamCommand::Metadata(Box::new(MetadataInput {
            starts_run: true,
            ..MetadataInput::default()
        })))
        .await;
    let Err(cursor_backend::actor::PostError::Failed(error)) = result else {
        panic!("the run start is refused: {result:?}");
    };
    assert!(
        error.contains("metadata intent requires active request context"),
        "error: {error}"
    );
    let _ = std::fs::remove_dir_all(&run_rig.root);
}

#[tokio::test]
async fn a_background_shell_action_is_recorded_only_the_first_time() {
    let rig = rig("stream-metadata-background");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    let action = || {
        let mut input = metadata("client_ready");
        input.client_message = Some(Box::new(agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::ConversationAction(
                agent::ConversationAction {
                    action: Some(agent::conversation_action::Action::BackgroundShellAction(
                        agent::BackgroundShellAction {
                            tool_call_id: "t1".into(),
                        },
                    )),
                    ..Default::default()
                },
            )),
        }));
        input
    };
    rig.actor
        .post_wait(StreamCommand::Metadata(Box::new(action())))
        .await
        .unwrap();
    rig.actor
        .post_wait(StreamCommand::Metadata(Box::new(action())))
        .await
        .unwrap();

    let types: Vec<String> = metadata_payloads(&rig)
        .iter()
        .map(|payload| payload["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        types,
        ["metadata", "background_shell_action", "metadata"],
        "types: {types:?}"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}
