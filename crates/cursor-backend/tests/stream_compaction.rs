//! The end of a compaction, told to the stream (Go `handleCompactionEvent`):
//! a stale token is ignored, an error fails the turn with its entry in the
//! history, and a good summary replaces the history, is published, and the
//! turn goes on — or ends, when the compaction was asked for by hand.

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::{Broker, Status};
use cursor_backend::compaction_entries::{Plan, TurnSummary};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::runtime::Runtime;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::TurnPlan;
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, ProviderStart, StreamDriver};
use cursor_backend::stream_handler::{CompactionEvent, Requests, StreamCommand, StreamHandler};
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::{AgentMode, kv_server_message};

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

fn compaction_plan(trigger: &str) -> Plan {
    Plan {
        trigger: trigger.into(),
        context_tokens: 50_000,
        context_window_size: 64_000,
        reserve_tokens: 1_000,
        messages_to_compact: 1,
        compact_turn_count: 1,
        existing_summary: String::new(),
        compacted_turns: vec![TurnSummary {
            user_text: "hi".into(),
            steps: vec!["read a file".into()],
        }],
        manual_instruction: String::new(),
        request_source: "auto".into(),
        current_turn_seq: 1,
        current_request_id: "r1".into(),
        preserve_current_turn_inputs: false,
        hook_message: String::new(),
        summary_model_call_id: "mc-compaction".into(),
        context_usage_percent: 78.0,
        message_count: 1,
        is_first_compaction: true,
        current_user_text: "hi".into(),
    }
}

fn compaction_event(
    token: u64,
    plan: Option<Plan>,
    summary: &str,
    error: Option<&str>,
) -> StreamCommand {
    StreamCommand::Compaction(Box::new(CompactionEvent {
        token,
        plan,
        summary_text: summary.into(),
        error: error.map(str::to_owned),
    }))
}

#[tokio::test]
async fn a_compaction_event_with_a_stale_token_is_ignored() {
    let rig = rig("stream-compaction-stale");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    // The stream's compaction token is 0; an event numbered 99 is from a
    // compaction that was superseded.
    rig.actor
        .post_wait(compaction_event(
            99,
            Some(compaction_plan("auto")),
            "summary",
            None,
        ))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "compacted_summary"),
        "a stale compaction touches nothing"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_failed_compaction_is_written_and_fails_the_turn() {
    let rig = rig("stream-compaction-error");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(compaction_event(
            0,
            Some(compaction_plan("auto")),
            "",
            Some("provider exploded"),
        ))
        .await
        .unwrap();
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let failed = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "compaction_failed")
        .expect("the failure is written to the history");
    let payload: serde_json::Value =
        serde_json::from_str(failed.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["error"]
            .as_str()
            .unwrap_or_default()
            .contains("provider exploded"),
        "payload: {payload}"
    );
    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert_eq!(status, Status::Failed);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_good_compaction_replaces_the_history_and_the_turn_goes_on() {
    let rig = rig("stream-compaction-good");
    run_and_drive(&rig).await;
    let answered = answer_blob_writes(&rig, 0);
    assert!(answered >= 1);

    rig.actor
        .post_wait(compaction_event(
            0,
            Some(compaction_plan("auto")),
            "Everything so far, compacted.",
            None,
        ))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "compacted_summary"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("Everything so far, compacted."))),
        "the summary replaces the compacted history: {:?}",
        loaded
            .entries
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "user_message"),
        "the compacted turn is gone from the history"
    );
    // The usage count starts over with the compacted history (Go
    // `applyCompactionPlan`'s reset).
    assert_eq!(loaded.token_details_used_tokens, 0);

    // The client is told the summary, then that it is complete, and the
    // turn resumes the provider.
    let events = server_events(&rig);
    assert!(
        events.iter().any(|event| matches!(event, ServerMessage::InteractionUpdate(update)
            if matches!(update.message, Some(cursor_proto::agent::v1::interaction_update::Message::Summary(_))))),
        "a summary message is published"
    );
    assert!(
        events.iter().any(|event| matches!(event, ServerMessage::InteractionUpdate(update)
            if matches!(update.message, Some(cursor_proto::agent::v1::interaction_update::Message::SummaryCompleted(_))))),
        "a summary-completed message is published"
    );
    assert_eq!(
        rig.provider.starts.lock().unwrap().len(),
        2,
        "an automatic compaction resumes the turn"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_manual_compaction_completes_the_turn() {
    let rig = rig("stream-compaction-manual");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    rig.actor
        .post_wait(compaction_event(
            0,
            Some(compaction_plan("manual")),
            "Everything so far, compacted.",
            None,
        ))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let status = rig.broker.with("r1", |s| s.status).unwrap();
    assert_eq!(
        status,
        Status::Completed,
        "a manual compaction ends the turn"
    );
    assert_eq!(
        rig.provider.starts.lock().unwrap().len(),
        1,
        "nothing is resumed after it"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}
