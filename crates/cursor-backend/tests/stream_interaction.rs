//! The question loop end to end: a provider pass that asks the user opens
//! an interaction query for the client; the client's answer is recorded in
//! the history and, everything answered, the provider is asked to go on (Go
//! `handleInteractionToolInvocation` and `handleInteractionResult`).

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

fn question_invocation() -> cursor_backend::provider_event::ToolInvocation {
    cursor_backend::provider_event::ToolInvocation {
        call_id: "c1".into(),
        tool_name: "AskQuestion".into(),
        args_json: r#"{"title":"pick one","questions":[{"id":"q1","prompt":"which?"}]}"#.into(),
        provider_item_id: String::new(),
        provider_call_id: String::new(),
        provider_status: String::new(),
    }
}

/// Runs the first pass into a waiting AskQuestion interaction and returns
/// the query the client was sent.
async fn open_question(rig: &Rig) -> u32 {
    run_and_drive(rig).await;
    assert!(answer_blob_writes(rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::ToolInvocation(question_invocation()))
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
    events
        .iter()
        .find_map(|event| {
            if let ServerMessage::InteractionQuery(query) = event {
                Some(query.id)
            } else {
                None
            }
        })
        .expect("an interaction query is published")
}

fn question_answer(id: u32) -> agent::InteractionResponse {
    agent::InteractionResponse {
        id,
        result: Some(
            agent::interaction_response::Result::AskQuestionInteractionResponse(
                agent::AskQuestionInteractionResponse {
                    result: Some(agent::AskQuestionResult {
                        result: Some(agent::ask_question_result::Result::Success(
                            agent::AskQuestionSuccess { answers: vec![] },
                        )),
                    }),
                },
            ),
        ),
    }
}

#[tokio::test]
async fn an_ask_question_is_dispatched_and_its_answer_resumes_the_turn() {
    let rig = rig("stream-interaction-question");
    let query_id = open_question(&rig).await;

    // The call is written to the history before the query went out.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let call = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_call")
        .expect("a tool_call entry is written");
    let payload: serde_json::Value =
        serde_json::from_str(call.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["tool_call_id"], "c1");
    assert_eq!(payload["tool_name"], "AskQuestion");

    // The pass waits for the user; the provider is not resumed yet.
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 1);
    assert_eq!(
        rig.broker.with("r1", |s| s.phase),
        Some(Phase::WaitingExternal)
    );

    // The client answers: the result is written, the card completed, and
    // the provider goes again.
    rig.actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            query_id,
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the answer writes the tool result");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload["result_text"]
            .as_str()
            .unwrap_or_default()
            .contains("ask question"),
        "payload: {payload}"
    );
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_answer_for_an_unknown_interaction_is_an_error() {
    let rig = rig("stream-interaction-missing");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    let result = rig
        .actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            77,
        ))))
        .await;
    let Err(cursor_backend::actor::PostError::Failed(error)) = result else {
        panic!("the answer is refused: {result:?}");
    };
    assert!(
        error.contains("pending interaction not found"),
        "error: {error}"
    );
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_second_answer_for_a_completed_interaction_is_ignored() {
    let rig = rig("stream-interaction-twice");
    let query_id = open_question(&rig).await;
    rig.actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            query_id,
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);

    // A reconnecting client may send the answer again; it is noise.
    rig.actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            query_id,
        ))))
        .await
        .unwrap();
    let results = rig
        .store
        .load("conv1")
        .unwrap()
        .unwrap()
        .entries
        .iter()
        .filter(|entry| entry.kind == "tool_result")
        .count();
    assert_eq!(results, 1);
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn the_turn_completes_after_the_answered_question() {
    let rig = rig("stream-interaction-complete");
    let query_id = open_question(&rig).await;
    rig.actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            query_id,
        ))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let start = rig.provider.starts.lock().unwrap()[1].clone();
    start
        .emit(ProviderEvent::TextDelta("thanks".into()))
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
    assert!(answer_blob_writes(&rig, before_end) >= 1);
    assert_eq!(rig.broker.with("r1", |s| s.status), Some(Status::Completed));
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn an_unanswered_question_times_out_into_a_synthetic_result() {
    let rig = rig("stream-interaction-timeout");
    let query_id = open_question(&rig).await;
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 1);

    // The answer never comes; the watchdog answers for the user (Go
    // `recoverStaleInteractionWithoutResponse`).
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "interaction_timeout".into(),
            exec_id: format!("{query_id}"),
            message_id: query_id,
            reason: "等待用户输入超时".into(),
        })
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the timeout writes the tool result");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    let text = payload["result_text"].as_str().unwrap_or_default();
    assert!(
        text.contains("\"status\":\"timeout\""),
        "payload: {payload}"
    );
    assert!(text.contains("interaction watchdog"), "payload: {payload}");
    // The recovery is recorded, the card completed, the provider resumed.
    let recovery = loaded
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "metadata"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("interaction_watchdog_recovery"))
        })
        .expect("a watchdog recovery metadata entry follows");
    let recovery_payload: serde_json::Value =
        serde_json::from_str(recovery.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(recovery_payload["value"]["tool_call_id"], "c1");
    assert_eq!(rig.provider.starts.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[tokio::test]
async fn a_timer_for_a_question_that_was_answered_is_noise() {
    let rig = rig("stream-interaction-timeout-late");
    let query_id = open_question(&rig).await;
    rig.actor
        .post_wait(StreamCommand::InteractionResult(Box::new(question_answer(
            query_id,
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

    // The timer fires late, its question already answered: nothing happens.
    rig.actor
        .post_wait(StreamCommand::TimerFired {
            kind: "interaction_timeout".into(),
            exec_id: format!("{query_id}"),
            message_id: query_id,
            reason: String::new(),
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
