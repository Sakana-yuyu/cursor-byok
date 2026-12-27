//! The local-state tools end to end (Go `handleLocalStateToolInvocation`):
//! a TodoWrite the model makes is executed in process — decoded, merged
//! into the conversation's todo list, answered with the summary text the
//! model reads and the tool call the client is shown — and ReadTodos reads
//! the list back through its filters.

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::Broker;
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

fn invocation(
    call_id: &str,
    tool: &str,
    args_json: &str,
) -> cursor_backend::provider_event::ToolInvocation {
    cursor_backend::provider_event::ToolInvocation {
        call_id: call_id.into(),
        tool_name: tool.into(),
        args_json: args_json.into(),
        provider_item_id: String::new(),
        provider_call_id: String::new(),
        provider_status: String::new(),
    }
}

/// Drives one provider pass that makes the given tool call and ends.
async fn pass_with_calls(
    rig: &Rig,
    pass_index: usize,
    calls: Vec<cursor_backend::provider_event::ToolInvocation>,
) {
    let start = rig.provider.starts.lock().unwrap()[pass_index].clone();
    for call in calls {
        start
            .emit(ProviderEvent::ToolInvocation(call))
            .await
            .unwrap();
    }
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
}

fn completed_tool_calls(rig: &Rig) -> Vec<agent::ToolCall> {
    use cursor_proto::agent::v1::interaction_update;
    server_events(rig)
        .into_iter()
        .filter_map(|event| {
            if let ServerMessage::InteractionUpdate(update) = event
                && let Some(interaction_update::Message::ToolCallCompleted(completed)) =
                    update.message
            {
                completed.tool_call
            } else {
                None
            }
        })
        .collect()
}

fn tool_result_texts(rig: &Rig) -> Vec<String> {
    let conversation = rig
        .store
        .load("conv1")
        .unwrap()
        .expect("the conversation exists");
    conversation
        .entries
        .iter()
        .filter(|entry| entry.kind == "tool_result")
        .filter_map(|entry| {
            let payload: serde_json::Value =
                serde_json::from_str(entry.payload.as_ref()?.get()).ok()?;
            payload["result_text"].as_str().map(str::to_owned)
        })
        .collect()
}

/// Go `handleTodoWriteToolInvocation` end to end: the write succeeds, the
/// model reads Go's exact summary text and the client is shown the finished
/// UpdateTodosToolCall carrying the effective merge flag.
#[tokio::test]
async fn todo_write_completes_immediately_with_the_applied_list() {
    let rig = rig("state-tools-write");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    pass_with_calls(
        &rig,
        0,
        vec![invocation(
            "c1",
            "TodoWrite",
            r#"{"todos":[{"id":"t1","content":"first task","status":"pending"}]}"#,
        )],
    )
    .await;

    let texts = tool_result_texts(&rig);
    assert!(
        texts
            .iter()
            .any(|text| text == "todo update success count=1 merge=false"),
        "the model reads Go's summary text, got {texts:?}"
    );
    let completed = completed_tool_calls(&rig);
    let call = completed
        .iter()
        .find_map(|call| match &call.tool {
            Some(agent::tool_call::Tool::UpdateTodosToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("the client is shown the finished UpdateTodosToolCall");
    let success = call
        .result
        .as_ref()
        .and_then(|result| match &result.result {
            Some(agent::update_todos_result::Result::Success(success)) => Some(success),
            _ => None,
        })
        .expect("the write succeeds");
    assert_eq!(success.total_count, 1);
    assert!(!success.was_merge);
    assert_eq!(success.todos[0].id, "t1");
    assert_eq!(success.todos[0].content, "first task");
    assert_eq!(success.todos[0].status, agent::TodoStatus::Pending as i32);
    assert!(
        success.todos[0].created_at > 0,
        "the timestamps are filled in"
    );
}

/// A merge write updates one item in place and keeps the rest; Go mutates
/// the call's args with the effective merge before showing it.
#[tokio::test]
async fn todo_write_merge_updates_in_place() {
    let rig = rig("state-tools-merge");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    pass_with_calls(
        &rig,
        0,
        vec![
            invocation(
                "c1",
                "TodoWrite",
                r#"{"todos":[{"id":"t1","content":"first"},{"id":"t2","content":"second"}]}"#,
            ),
            invocation(
                "c2",
                "TodoWrite",
                r#"{"merge":true,"todos":[{"id":"t1","status":"completed"}]}"#,
            ),
        ],
    )
    .await;

    let completed = completed_tool_calls(&rig);
    let merge_call = completed
        .iter()
        .filter_map(|call| match &call.tool {
            Some(agent::tool_call::Tool::UpdateTodosToolCall(call)) => Some(call),
            _ => None,
        })
        .nth(1)
        .expect("the second write is shown");
    assert!(
        merge_call
            .args
            .as_ref()
            .map(|args| args.merge)
            .unwrap_or(false),
        "the visible args carry the effective merge"
    );
    let success = merge_call
        .result
        .as_ref()
        .and_then(|result| match &result.result {
            Some(agent::update_todos_result::Result::Success(success)) => Some(success),
            _ => None,
        })
        .expect("the merge succeeds");
    assert!(success.was_merge);
    assert_eq!(success.total_count, 2);
    let first = success.todos.iter().find(|todo| todo.id == "t1").unwrap();
    assert_eq!(first.status, agent::TodoStatus::Completed as i32);
    assert_eq!(
        first.content, "first",
        "the content survives a status-only update"
    );
}

/// An explicit merge=false may not drop active todos: Go rejects with the
/// exact base error plus the missing ids. (Without the explicit flag the
/// same call is silently upgraded to a merge — `shouldMergeTodoUpdate`.)
#[tokio::test]
async fn todo_write_replace_omitting_active_todos_is_rejected() {
    let rig = rig("state-tools-reject");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    pass_with_calls(
        &rig,
        0,
        vec![
            invocation(
                "c1",
                "TodoWrite",
                r#"{"todos":[{"id":"t1","content":"first"},{"id":"t2","content":"second"}]}"#,
            ),
            invocation(
                "c2",
                "TodoWrite",
                r#"{"merge":false,"todos":[{"id":"t1","content":"first"}]}"#,
            ),
        ],
    )
    .await;

    let texts = tool_result_texts(&rig);
    assert!(
        texts.iter().any(|text| text.starts_with(
            "todo update rejected: merge=false may only omit completed or cancelled todos"
        ) && text.contains("t2")),
        "the rejection carries Go's text and the missing id, got {texts:?}"
    );
}

/// ReadTodos projects the written list back through its filters.
#[tokio::test]
async fn read_todos_filters_the_projected_list() {
    let rig = rig("state-tools-read");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    pass_with_calls(
        &rig,
        0,
        vec![
            invocation(
                "c1",
                "TodoWrite",
                r#"{"todos":[{"id":"t1","content":"first"},{"id":"t2","content":"second","status":"completed"}]}"#,
            ),
            invocation("c2", "ReadTodos", r#"{"status_filter":["pending"]}"#),
        ],
    )
    .await;

    let texts = tool_result_texts(&rig);
    assert!(
        texts.iter().any(|text| text == "todo read success count=1"),
        "only the pending todo passes the filter, got {texts:?}"
    );
    let completed = completed_tool_calls(&rig);
    let read_call = completed
        .iter()
        .find_map(|call| match &call.tool {
            Some(agent::tool_call::Tool::ReadTodosToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("the client is shown the finished ReadTodosToolCall");
    let success = read_call
        .result
        .as_ref()
        .and_then(|result| match &result.result {
            Some(agent::read_todos_result::Result::Success(success)) => Some(success),
            _ => None,
        })
        .expect("the read succeeds");
    assert_eq!(success.todos.len(), 1);
    assert_eq!(success.todos[0].id, "t1");
}

/// Malformed arguments complete with the decode error and an empty-args
/// call, the way Go's error path builds it.
#[tokio::test]
async fn malformed_todo_write_completes_with_the_decode_error() {
    let rig = rig("state-tools-decode");
    run_and_drive(&rig).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);

    pass_with_calls(
        &rig,
        0,
        vec![invocation("c1", "TodoWrite", r#"{"todos":[1]}"#)],
    )
    .await;

    let texts = tool_result_texts(&rig);
    assert!(
        texts
            .iter()
            .any(|text| text == "todo item must be an object"),
        "the model reads the decode error, got {texts:?}"
    );
    let completed = completed_tool_calls(&rig);
    let call = completed
        .iter()
        .find_map(|call| match &call.tool {
            Some(agent::tool_call::Tool::UpdateTodosToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("the error completion is still shown");
    assert!(
        call.args
            .as_ref()
            .map(|args| args.todos.is_empty())
            .unwrap_or(false),
        "the visible call carries empty args"
    );
    assert!(
        matches!(
            call.result
                .as_ref()
                .and_then(|result| result.result.as_ref()),
            Some(agent::update_todos_result::Result::Error(_))
        ),
        "the result is the error"
    );
}
