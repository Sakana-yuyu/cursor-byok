//! The milestone end-to-end: one user message in, one plain answer out.
//! Everything on the way is the real assembly — the actor, the store, the
//! broker, the compiler, the driver — except the provider, which answers
//! from a script. Compared against Go's behavior piece by piece: the
//! compiled request's shape, the history entries and their order, the
//! summary trio and its text, the completion and what the usage store
//! records.

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::{Broker, Status};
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
use cursor_proto::agent::v1::{AgentMode, interaction_update, kv_server_message};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

/// The client's user message, as its protojson — the shape `handleRunIntent`
/// normalizes into the history.
fn plan() -> TurnPlan {
    let message = cursor_proto::agent::v1::UserMessage {
        text: "what is ownership".into(),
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
        latest_user_text: "what is ownership".into(),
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
struct ScriptedProvider {
    starts: Mutex<Vec<ProviderStart>>,
}

impl ProviderLauncher for ScriptedProvider {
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
    usage: Arc<UsageStore>,
    provider: Arc<ScriptedProvider>,
    driver: StreamDriver<Arc<ScriptedProvider>>,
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
            today: "2025-01-15".into(),
            sections: Default::default(),
        },
        delegation: None,
    };
    let actor = Actor::spawn(handler);
    let provider = Arc::new(ScriptedProvider::default());
    let usage = Arc::new(UsageStore::new(root.to_str().unwrap()));
    let driver = StreamDriver::new(
        "r1",
        store.clone(),
        usage.clone(),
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
        usage,
        provider,
        driver,
    }
}

fn server_events(rig: &Rig) -> Vec<ServerMessage> {
    rig.broker
        .read("r1", 0)
        .unwrap()
        .into_iter()
        .filter_map(|event| event.message.and_then(|message| message.message))
        .collect()
}

/// Answers every blob write the client is asked to store, the way the test
/// harnesses of the driver do — the completion checkpoint waits for them.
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

#[tokio::test]
async fn a_single_turn_runs_end_to_end() {
    let rig = rig("single-turn");

    // 1. The user's message arrives as a run intent; the actor prepares the
    // turn and the driver asks the provider for a pass.
    rig.actor
        .post_wait(StreamCommand::Run(Box::new(plan())))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // 2. The compiled request went to the provider exactly once: a system
    // prompt first, the user's text replayed as the last message — the shape
    // Go's DefaultPromptCompiler produces (its content is pinned by the
    // prompt_compile golden tests).
    let start = {
        let starts = rig.provider.starts.lock().unwrap();
        assert_eq!(starts.len(), 1, "one provider pass starts");
        starts[0].clone()
    };
    let messages = &start.stream_request.messages;
    assert!(
        messages.len() >= 2,
        "system prompt plus the user message: {messages:?}"
    );
    assert_eq!(messages[0].role, "system");
    assert!(
        !messages[0].content.is_empty(),
        "the system prompt is compiled, not blank"
    );
    let last = messages.last().unwrap();
    assert_eq!(last.role, "user");
    assert!(
        last.content.contains("what is ownership"),
        "the user's text is replayed: {:?}",
        last.content
    );
    assert!(
        start.stream_request.max_tokens > 0,
        "the output budget is resolved"
    );

    // 3. The stub provider streams one answer and finishes the pass.
    start
        .emit(ProviderEvent::TextDelta("Ownership is ".into()))
        .await
        .unwrap();
    start
        .emit(ProviderEvent::TextDelta("a memory model.".into()))
        .await
        .unwrap();
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "stop".into(),
            usage: Usage {
                input_tokens: 42,
                output_tokens: 7,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // The completion checkpoint's blobs need the client's confirmation.
    assert!(answer_blob_writes(&rig, 0) >= 1);

    // 4. The history carries the turn: the user's message, the assistant's
    // answer as one text entry (Go `flushAssistantText`), and the completed
    // metadata that closes the turn.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let kinds: Vec<&str> = loaded
        .entries
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        ["user_message", "assistant_text", "metadata"],
        "kinds: {kinds:?}"
    );
    let assistant = &loaded.entries[1];
    let payload: serde_json::Value =
        serde_json::from_str(assistant.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(
        payload["text"], "Ownership is a memory model.",
        "the two deltas flush as one entry: {payload}"
    );

    // 5. The summary trio is published in order — started, the summary text,
    // completed — and the text is Go's `buildTurnSummaryText` shape: the
    // user's words, a full-width colon, the assistant's latest text.
    let events = server_events(&rig);
    let summary_positions: Vec<(usize, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            let ServerMessage::InteractionUpdate(update) = event else {
                return None;
            };
            match update.message.as_ref()? {
                interaction_update::Message::SummaryStarted(_) => Some((index, "started")),
                interaction_update::Message::Summary(_) => Some((index, "summary")),
                interaction_update::Message::SummaryCompleted(_) => Some((index, "completed")),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        summary_positions
            .iter()
            .map(|(_, kind)| *kind)
            .collect::<Vec<_>>(),
        ["started", "summary", "completed"],
        "the trio in order: {summary_positions:?}"
    );
    let summary_text = events
        .iter()
        .find_map(|event| {
            if let ServerMessage::InteractionUpdate(update) = event
                && let Some(interaction_update::Message::Summary(summary)) = &update.message
            {
                return Some(summary.summary.clone());
            }
            None
        })
        .expect("a summary is published");
    assert_eq!(
        summary_text, "what is ownership：Ownership is a memory model.",
        "Go's user:text full-width-colon assistant:text shape"
    );

    // 6. The turn is completed: the stream's terminal status, and the usage
    // store records both the provider call and the finalized turn with the
    // reported tokens.
    assert_eq!(rig.broker.with("r1", |s| s.status), Some(Status::Completed));
    rig.usage.flush().unwrap();
    let usage_body = std::fs::read_to_string(rig.root.join("usage.json")).unwrap();
    let usage_doc: serde_json::Value = serde_json::from_str(&usage_body).unwrap();
    let usage_events = usage_doc["recent_events"].as_array().expect("events array");
    let provider_call = usage_events
        .iter()
        .find(|event| event["kind"] == "provider_call")
        .expect("the provider call is recorded");
    assert_eq!(provider_call["status"], "completed");
    assert_eq!(provider_call["input_tokens"], 42);
    assert_eq!(provider_call["output_tokens"], 7);
    let turn = usage_events
        .iter()
        .find(|event| event["kind"] == "turn_finalized")
        .expect("the finalized turn is recorded");
    assert_eq!(turn["status"], "completed");
    assert_eq!(turn["input_tokens"], 42, "the turn aggregates the pass");

    // And the completion publishes a checkpoint before the turn ends (Go's
    // completion order, pinned in the driver tests).
    let checkpoint = server_events(&rig)
        .iter()
        .any(|event| matches!(event, ServerMessage::ConversationCheckpointUpdate(_)));
    assert!(checkpoint, "a checkpoint is published for the client");

    let _ = std::fs::remove_dir_all(&rig.root);
}
