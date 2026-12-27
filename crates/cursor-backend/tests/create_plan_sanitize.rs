//! Go `sanitizeCreatePlanInvocationForCurrentPlan`: a CreatePlan call
//! whose conversation already carries a plan is stripped of its name
//! before the client sees it, re-marshaled the way Go's encoding/json
//! writes the proto struct. The stream-level tests drive real passes to
//! watch the sanitization land in the history the client reads.

use std::sync::{Arc, Mutex};

use cursor_backend::actor::Actor;
use cursor_backend::broker::Broker;
use cursor_backend::create_plan_sanitize::sanitize;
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

// ---- pure: the decision ----

#[test]
fn a_call_without_a_name_is_left_alone() {
    assert_eq!(sanitize(r#"{"plan":"do it"}"#, true).unwrap(), None);
}

#[test]
fn a_conversation_without_a_plan_keeps_the_name() {
    assert_eq!(
        sanitize(r#"{"name":"my plan","plan":"do it"}"#, false).unwrap(),
        None
    );
}

#[test]
fn an_empty_args_document_decodes_to_the_default_message() {
    assert_eq!(sanitize("", true).unwrap(), None);
}

#[test]
fn undecodable_args_are_the_recoverable_error() {
    let error = sanitize("not json at all", true).unwrap_err();
    assert!(
        error.starts_with("decode CreatePlan args failed"),
        "Go's prefix, got: {error}"
    );
}

// ---- pure: the encoding/json shape Go re-marshals with ----

#[test]
fn the_sanitized_args_carry_no_name_in_go_json_shape() {
    let sanitized = sanitize(
        r#"{"name":"dropped","plan":"the plan","overview":"an overview","is_project":true}"#,
        true,
    )
    .unwrap()
    .expect("a plan-carrying conversation triggers the rewrite");
    let parsed: serde_json::Value = serde_json::from_str(&sanitized).unwrap();
    assert!(
        parsed.get("name").is_none(),
        "the name is dropped entirely — omitempty removes the cleared field"
    );
    assert_eq!(parsed["plan"], "the plan");
    assert_eq!(parsed["overview"], "an overview");
    // Go's struct tag is `is_project` — snake_case, not the protojson
    // `isProject` — because encoding/json reads the struct tags.
    assert_eq!(parsed["is_project"], true);
    assert!(parsed.get("isProject").is_none());
}

#[test]
fn go_json_field_order_and_omitempty() {
    // encoding/json writes struct fields in declaration order and drops
    // zero values; an all-default message is `{}`.
    let sanitized = sanitize(r#"{"name":"x"}"#, true).unwrap().unwrap();
    assert_eq!(sanitized, "{}");

    let sanitized = sanitize(r#"{"name":"x","plan":"p","overview":"o"}"#, true)
        .unwrap()
        .unwrap();
    assert_eq!(sanitized, r#"{"plan":"p","overview":"o"}"#);
}

#[test]
fn todos_marshal_with_numeric_status_and_snake_timestamps() {
    let sanitized = sanitize(
        r#"{"name":"x","todos":[{"id":"t1","content":"c","status":2,"created_at":11,"updated_at":22,"dependencies":["t0"]}]}"#,
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        sanitized,
        r#"{"todos":[{"id":"t1","content":"c","status":2,"created_at":11,"updated_at":22,"dependencies":["t0"]}]}"#
    );
}

#[test]
fn phases_marshal_nested_in_declaration_order() {
    let sanitized = sanitize(
        r#"{"name":"x","phases":[{"name":"phase one","todos":[{"id":"t1","content":"c"}]}]}"#,
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        sanitized,
        r#"{"phases":[{"name":"phase one","todos":[{"id":"t1","content":"c"}]}]}"#
    );
}

#[test]
fn strings_html_escape_like_go() {
    // encoding/json escapes <, > and & in strings.
    let sanitized = sanitize(r#"{"name":"x","plan":"a<b>&c"}"#, true)
        .unwrap()
        .unwrap();
    assert_eq!(sanitized, "{\"plan\":\"a\\u003cb\\u003e\\u0026c\"}");
}

// ---- stream: the wiring ----

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan() -> cursor_backend::service_run_effects::TurnPlan {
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
        // CreatePlan is a Plan-mode tool in Go's catalog.
        mode: AgentMode::Plan,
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

fn server_events(rig: &Rig) -> Vec<ServerMessage> {
    rig.broker
        .read("r1", 0)
        .unwrap()
        .into_iter()
        .filter_map(|event| event.message.and_then(|message| message.message))
        .collect()
}

fn answer_blob_writes(rig: &Rig) {
    for event in server_events(rig) {
        if let ServerMessage::KvServerMessage(kv) = event
            && matches!(kv.message, Some(kv_server_message::Message::SetBlobArgs(_)))
        {
            rig.driver.answer_blob(kv.id, None).unwrap();
        }
    }
}

async fn run_create_plan_pass(rig: &Rig, args_json: &str) {
    rig.actor
        .post_wait(StreamCommand::Run(Box::new(plan())))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    answer_blob_writes(rig);
    let start = rig.provider.starts.lock().unwrap()[0].clone();
    start
        .emit(ProviderEvent::ToolInvocation(
            cursor_backend::provider_event::ToolInvocation {
                call_id: "c1".into(),
                tool_name: "CreatePlan".into(),
                args_json: args_json.into(),
                provider_item_id: String::new(),
                provider_call_id: String::new(),
                provider_status: String::new(),
            },
        ))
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
}

/// The arguments of the written CreatePlan tool_call entry — what the
/// client decodes out of the protojson `tool_call` the history carries.
fn written_args(rig: &Rig) -> serde_json::Value {
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let call = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_call")
        .expect("a tool_call entry is written");
    let payload: serde_json::Value =
        serde_json::from_str(call.payload.as_ref().unwrap().get()).unwrap();
    payload["tool_call"]["createPlanToolCall"]["args"].clone()
}

/// Seeds the conversation with a runtime_state entry carrying a plan, as
/// the structured-state projection reads it.
fn seed_plan(rig: &Rig) {
    rig.store
        .append(
            "conv1",
            vec![HistoryEntry {
                turn_seq: 1,
                request_id: "r1".into(),
                role: "system".into(),
                kind: "runtime_state".into(),
                payload: serde_json::value::RawValue::from_string(
                    r#"{"plan_text":"the existing plan"}"#.into(),
                )
                .ok(),
                ..HistoryEntry::default()
            }],
        )
        .unwrap();
}

#[tokio::test]
async fn a_named_create_plan_in_a_planless_conversation_keeps_its_args() {
    let rig = rig("create-plan-keep");
    run_create_plan_pass(&rig, r#"{"name":"my plan","plan":"steps"}"#).await;

    let args = written_args(&rig);
    assert_eq!(
        args["name"], "my plan",
        "no current plan — nothing stripped"
    );
}

#[tokio::test]
async fn a_named_create_plan_with_a_current_plan_loses_the_name() {
    let rig = rig("create-plan-strip");
    seed_plan(&rig);
    run_create_plan_pass(&rig, r#"{"name":"my plan","plan":"steps"}"#).await;

    let args = written_args(&rig);
    assert!(
        args.get("name").is_none(),
        "the name is stripped before dispatch, got: {args}"
    );
    assert_eq!(args["plan"], "steps");
}

#[tokio::test]
async fn undecodable_create_plan_args_complete_as_a_pre_dispatch_error() {
    let rig = rig("create-plan-bad");
    run_create_plan_pass(&rig, "{{{{").await;

    // Go answers the call with the recoverable error rather than asking
    // the client: the result text carries the decode failure.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result")
        .expect("the call is answered with its error");
    let payload: serde_json::Value =
        serde_json::from_str(result.payload.as_ref().unwrap().get()).unwrap();
    let text = payload["result_text"].as_str().unwrap_or("");
    assert!(
        text.contains("decode CreatePlan args failed"),
        "Go's recoverable error text, got: {text}"
    );
}
