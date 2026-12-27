use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::{Broker, Status};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::provider_event::ProviderEvent;
use cursor_backend::runtime::Runtime;
use cursor_backend::service_cancel::CancelIntent;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::TurnPlan;
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, ProviderStart, StreamDriver};
use cursor_backend::stream_handler::{Requests, StreamCommand, StreamHandler};
use cursor_backend::turn::Usage;
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::{AgentMode, interaction_update, kv_server_message};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan() -> TurnPlan {
    // The client writes the user message as the protojson of its proto.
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

fn checkpoint_positions(events: &[ServerMessage]) -> Vec<usize> {
    events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            matches!(event, ServerMessage::ConversationCheckpointUpdate(_)).then_some(index)
        })
        .collect()
}

fn turn_ended_position(events: &[ServerMessage]) -> Option<usize> {
    events.iter().position(|event| {
        matches!(event, ServerMessage::InteractionUpdate(update) if update
            .message
            .as_ref()
            .is_some_and(|message| matches!(message, interaction_update::Message::TurnEnded(_))))
    })
}

#[tokio::test]
async fn run_requests_publish_the_checkpoint_and_start_a_provider_pass() {
    let rig = rig("stream-driver-run");
    run_and_drive(&rig).await;

    let starts = rig.provider.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    let start = starts[0].clone();
    drop(starts);
    assert_eq!(start.token, 1);
    assert_eq!(start.request_id, "r1");
    assert_eq!(start.conversation_id, "conv1");
    assert_eq!(start.model_id, "m");
    assert!(!start.model_call_id.is_empty());
    assert!(start.max_tokens > 0);
    assert_eq!(rig.broker.with("r1", |s| s.provider_active), Some(true));

    // The forced checkpoint is behind blob sync: first the client is given
    // the checkpoint's blobs, then answering them publishes the checkpoint
    // itself. The projected turn names the user-message blob and the turn
    // blob, so there is more than one write.
    let events = server_events(&rig);
    assert!(matches!(
        events.first(),
        Some(ServerMessage::KvServerMessage(_))
    ));
    assert!(
        events
            .iter()
            .all(|event| matches!(event, ServerMessage::KvServerMessage(_))),
        "events: {events:?}"
    );
    let writes = events.len();
    assert_eq!(answer_blob_writes(&rig, 0), writes);
    let events = server_events(&rig);
    assert_eq!(checkpoint_positions(&events), vec![writes]);

    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn complete_turn_consumption_matches_go_completion_order() {
    let rig = rig("stream-driver-complete");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let answered = server_events(&rig).len();

    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::TextDelta("answer".into()))
        .await
        .unwrap();
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "stop".into(),
            usage: Usage {
                input_tokens: 12,
                output_tokens: 3,
                cache_read_tokens: 4,
                cache_write_tokens: 5,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // Assistant text is flushed before the terminal metadata entry (Go writes
    // `turn_completed` as a metadata entry's payload type).
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let kinds: Vec<&str> = loaded
        .entries
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(kinds, ["user_message", "assistant_text", "metadata"]);
    let terminal = &loaded.entries[2];
    let payload: serde_json::Value =
        serde_json::from_str(terminal.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["type"], "turn_completed");
    assert_eq!(
        payload["value"]["model_call_id"],
        start.model_call_id.as_str()
    );
    let assistant = &loaded.entries[1];
    let payload: serde_json::Value =
        serde_json::from_str(assistant.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["text"], "answer");
    assert_eq!(
        loaded.last_provider_call.as_ref().unwrap().status,
        "completed"
    );
    assert_eq!(
        loaded.last_provider_call.as_ref().unwrap().model_call_id,
        start.model_call_id
    );
    assert_eq!(loaded.token_details_used_tokens, 21);

    // Provider-call usage is recorded first, then the finalized turn event.
    let aggregate = rig.driver.usage().lookup_event("r1").unwrap().unwrap();
    assert_eq!(aggregate.input_tokens, 12);
    assert_eq!(aggregate.output_tokens, 3);
    assert_eq!(aggregate.cache_read_tokens, 4);
    assert_eq!(aggregate.cache_write_tokens, 5);

    // The completion checkpoint waits for the assistant-text blob; once the
    // client confirms the new blobs, the checkpoint is published before
    // TurnEnded.
    assert!(answer_blob_writes(&rig, answered) >= 1);
    let events = server_events(&rig);
    let checkpoint = checkpoint_positions(&events);
    assert_eq!(checkpoint.len(), 2);
    let turn_ended = turn_ended_position(&events);
    assert!(turn_ended.is_some(), "events: {events:?}");
    assert!(checkpoint[1] < turn_ended.unwrap());
    assert_eq!(rig.broker.with("r1", |s| s.status), Some(Status::Completed));

    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn cancel_outbound_publishes_terminal_cancel_checkpoint_before_canceling() {
    let rig = rig("stream-driver-cancel");
    run_and_drive(&rig).await;
    // The initial checkpoint is left waiting for its blob writes, so the
    // cancel's terminal checkpoint queues behind the same unconfirmed blobs.
    let writes = server_events(&rig).len();

    rig.actor
        .post_wait(StreamCommand::Cancel(CancelIntent {
            request_id: "r1".into(),
            reason: "stop".into(),
            terminal_status: String::new(),
        }))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // The terminal cancel checkpoint replaces the waiting one behind the same
    // blobs: nothing new is written and the stream is not canceled yet.
    assert_eq!(server_events(&rig).len(), writes);
    assert_eq!(
        rig.broker.with("r1", |s| s.status.is_terminal()),
        Some(false)
    );

    // Once the client confirms the blobs, the one checkpoint that is ever
    // published is the terminal cancel one, and TurnEnded follows it.
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let events = server_events(&rig);
    let checkpoint = checkpoint_positions(&events);
    assert_eq!(checkpoint.len(), 1, "events: {events:?}");
    let turn_ended = turn_ended_position(&events);
    assert!(turn_ended.is_some(), "events: {events:?}");
    assert!(checkpoint[0] < turn_ended.unwrap());
    assert_eq!(rig.broker.with("r1", |s| s.status), Some(Status::Canceled));

    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_checkpoint_whose_blob_writes_time_out_fails_the_sync() {
    let rig = rig("stream-driver-blob-timeout");
    run_and_drive(&rig).await;

    // The blob writes of the first checkpoint are never answered; when the
    // timer goes off the wait is given up (Go `handleCheckpointBlobTimeout`).
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "checkpoint_blobs".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let (status, phase) = rig
        .broker
        .with("r1", |s| (s.status, s.phase))
        .expect("the stream exists");
    assert_eq!(status, Status::Failed);
    assert_eq!(phase, cursor_backend::broker::Phase::Failed);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_checkpoint_whose_blobs_are_confirmed_survives_the_timer() {
    let rig = rig("stream-driver-blob-confirmed");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "checkpoint_blobs".into(),
            exec_id: String::new(),
            message_id: 0,
            reason: String::new(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let status = rig
        .broker
        .with("r1", |s| s.status)
        .expect("the stream exists");
    assert_ne!(status, Status::Failed);
    let _ = std::fs::remove_dir_all(&rig.root);
}

fn orphan_timer() -> StreamCommand {
    StreamCommand::TimerFired {
        kind: "orphan_cancel".into(),
        exec_id: String::new(),
        message_id: 0,
        reason: String::new(),
    }
}

#[tokio::test]
async fn an_orphaned_stream_whose_work_goes_on_is_given_time_then_interrupted() {
    let rig = rig("stream-driver-orphan-give-up");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    // The provider is mid-pass and nobody listens: the first fires only take
    // note — the client may come back (Go `streamTimerOrphanCancel`).
    for _ in 0..12 {
        rig.actor.post_wait(orphan_timer()).await.unwrap();
    }
    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert_eq!(status, Status::Streaming, "still given time after 12 fires");

    // The thirteenth is one too many: the stream is given up on, interrupted
    // rather than canceled, for a canceled turn is taken out of the history.
    rig.actor.post_wait(orphan_timer()).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert!(
        status.is_terminal(),
        "given up after the deferrals, is {status:?}"
    );

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let statuses: Vec<String> = loaded
        .entries
        .iter()
        .filter(|entry| entry.kind == "metadata")
        .filter_map(|entry| entry.payload.as_ref())
        .filter_map(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
        .filter(|payload| payload["type"] == "control")
        .filter_map(|payload| payload["value"]["status"].as_str().map(str::to_owned))
        .collect();
    assert!(
        statuses.iter().any(|status| status == "interrupted"),
        "the turn ends interrupted: {statuses:?}"
    );
    assert!(
        !statuses.iter().any(|status| status == "canceled"),
        "never canceled, a canceled turn is taken out of the history: {statuses:?}"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_orphaned_stream_with_a_listener_is_left_alone() {
    let rig = rig("stream-driver-orphan-listening");
    run_and_drive(&rig).await;
    let _subscription = rig.broker.subscribe("r1").unwrap();

    for _ in 0..13 {
        rig.actor.post_wait(orphan_timer()).await.unwrap();
    }
    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert_eq!(
        status,
        Status::Streaming,
        "a listener means the client is there"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}
