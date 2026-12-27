//! The production local adapter end to end: a scheduler task request in,
//! a real worker loop against a provider stand-in, checkpoints in the
//! scheduler, the scheduler's result shape out.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use cursor_backend::delegated_compaction::{SummaryEvent, SummaryProvider, SummaryRequest};
use cursor_backend::delegated_prepare::{Compiled, Compiler};
use cursor_backend::delegated_runner::UsageRecord;
use cursor_backend::delegation_local::{ChannelSpec, LocalAdapter};
use cursor_backend::delegation_scheduler::{
    Cancel, Config as SchedulerConfig, Executor, Request, Scheduler,
};
use cursor_backend::history::ConversationFile;
use cursor_backend::model::send::{Channel, Client, Timeouts};
use cursor_backend::model::types::{Message, StreamRequest};
use cursor_backend::supervisor_aggregate::WorkerRequest;
use cursor_backend::supervisor_coordinator::BoxFuture;
use cursor_backend::supervisor_helpers::WorkerContract;
use cursor_proto::agent::v1::AgentMode;

/// A scheduler that never runs anything itself: the test drives the
/// adapter's executor by hand, the scheduler is the checkpoint sink.
fn scheduler() -> Scheduler<WorkerRequest> {
    // The scheduler's own executor never finishes: the test drives the
    // adapter by hand, and the task must stay non-terminal for its
    // checkpoints to validate.
    let executor: Executor<WorkerRequest> = Arc::new(|_cancel, _request| {
        Box::pin(async move { std::future::pending().await }) as BoxFuture<'static, _>
    });
    Scheduler::new(SchedulerConfig::default(), executor)
}

#[derive(Clone, Default)]
struct Upstream {
    replies: Arc<Mutex<Vec<(u16, String)>>>,
    bodies: Arc<Mutex<Vec<String>>>,
}

async fn answer(State(upstream): State<Upstream>, body: Bytes) -> Response {
    upstream
        .bodies
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&body).into_owned());
    let reply = upstream.replies.lock().unwrap().remove(0);
    Response::builder()
        .status(reply.0)
        .body(Body::from(reply.1))
        .unwrap()
}

async fn serve(replies: Vec<(u16, String)>) -> (Upstream, String) {
    let upstream = Upstream::default();
    *upstream.replies.lock().unwrap() = replies;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (upstream, base)
}

fn text(text: &str) -> String {
    let delta =
        serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn tool_call(name: &str, args: &str) -> String {
    let delta = serde_json::json!({"choices": [{"delta": {"tool_calls": [{
        "index": 0, "id": "call_1", "type": "function",
        "function": {"name": name, "arguments": args}
    }]}, "finish_reason": "tool_calls"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

struct TestCompiler;

impl Compiler for TestCompiler {
    fn compile(
        &self,
        _: &ConversationFile,
        _: AgentMode,
        _: &str,
        _: &str,
    ) -> Result<Compiled, String> {
        Ok(Compiled {
            messages: vec![Message {
                role: "system".into(),
                content: "you are a worker".into(),
                ..Default::default()
            }],
            tools: vec![
                r#"{"type":"function","function":{"name":"Read","description":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}"#.into(),
            ],
            stable_message_count: 1,
        })
    }
}

struct NoSummary;

impl SummaryProvider for NoSummary {
    fn stream(
        &mut self,
        _: &SummaryRequest,
        _: &mut dyn FnMut(SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        Err("no summaries here".into())
    }
}

struct Rig {
    adapter: Arc<LocalAdapter>,
    visible: Arc<Mutex<Vec<String>>>,
    usage: Arc<Mutex<Vec<UsageRecord>>>,
}

fn rig(base: &str, scheduler: Scheduler<WorkerRequest>) -> Rig {
    let visible = Arc::new(Mutex::new(Vec::new()));
    let usage = Arc::new(Mutex::new(Vec::new()));
    let template: StreamRequest = serde_json::from_value(serde_json::json!({
        "model_call_id": "x", "provider": "openai", "base_url": base,
        "model_id": "m", "conversation_id": "c",
        "messages": [{ "role": "user", "content": "x" }],
    }))
    .unwrap();
    let adapter = LocalAdapter {
        compiler: Arc::new(TestCompiler),
        channel_for: Arc::new(move |_| {
            Ok(ChannelSpec {
                channel: Channel {
                    api_key: "k".into(),
                    protocol_mode: "fixed".into(),
                    protocol_group: "chat_completions".into(),
                    ..Channel::default()
                },
                client: Client::direct().unwrap(),
                template: template.clone(),
                configured_max_tokens: 0,
                configured_from_channel: false,
                context_window: Some(128_000),
            })
        }),
        parent_conversation: Arc::new(|_| Ok(None)),
        summaries: Arc::new(|| Box::new(NoSummary)),
        mcp: None,
        bridge: None,
        learn_context_window: Arc::new(|_, _| {}),
        visible: {
            let visible = visible.clone();
            Arc::new(move |task, text| {
                visible
                    .lock()
                    .unwrap()
                    .push(format!("{task}: {}", text.trim()))
            })
        },
        usage: {
            let usage = usage.clone();
            Arc::new(move |record| usage.lock().unwrap().push(record))
        },
        scheduler,
        timeouts: Timeouts::default(),
        first_event_timeout: Duration::from_secs(5),
        max_passes: 0,
        sequence: AtomicU64::new(0),
    };
    Rig {
        adapter: Arc::new(adapter),
        visible,
        usage,
    }
}

fn worker_request(id: &str) -> WorkerRequest {
    WorkerRequest {
        id: id.into(),
        prompt: "investigate the repo".into(),
        model_id: "m".into(),
        execution_mode: "local".into(),
        ..Default::default()
    }
}

fn request(id: &str) -> Request<WorkerRequest> {
    Request {
        id: id.into(),
        data: worker_request(id),
        queue_timeout: Duration::from_secs(1),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_worker_runs_end_to_end_through_the_adapter() {
    let (_upstream, base) = serve(vec![(200, text("the answer"))]).await;
    let rig = rig(&base, scheduler());
    let result = rig.adapter.clone().executor()(Cancel::detached(), request("task-1")).await;
    assert_eq!(result.error, None);
    assert_eq!(result.output, "the answer");
    assert_eq!(
        result.metadata.get("task_id").map(String::as_str),
        Some("task-1"),
        "the identity metadata rides the result: {:?}",
        result.metadata
    );
    assert!(
        result.metadata.contains_key("provider_pass"),
        "the pass count is recorded: {:?}",
        result.metadata
    );
    assert_eq!(rig.usage.lock().unwrap().len(), 1, "one model call ran");
    let _progress_lines = rig.visible.lock().unwrap().len();
}

#[tokio::test]
async fn a_failing_provider_comes_back_as_the_task_error() {
    let (_upstream, base) = serve(vec![(500, "upstream broken".into())]).await;
    let rig = rig(&base, scheduler());
    let result = rig.adapter.clone().executor()(Cancel::detached(), request("task-2")).await;
    assert!(
        result.error.is_some(),
        "the provider failure is the task's error: {result:?}"
    );
}

#[tokio::test]
async fn checkpoints_land_in_the_scheduler_for_a_supervised_worker() {
    let (_upstream, base) = serve(vec![
        (200, tool_call("Read", r#"{"path":"x"}"#)),
        (200, text("done")),
    ])
    .await;
    let scheduler = scheduler();
    let contract = WorkerContract {
        aggregate_id: "agg-1".into(),
        task_id: "task-3".into(),
        round: 1,
        ..Default::default()
    };
    let mut request = request("task-3");
    request.contract = Some(contract);
    // The worker must be registered for its checkpoints to validate.
    let registration = request.clone();
    scheduler.submit(registration).unwrap();
    let rig = rig(&base, scheduler.clone());
    let result = rig.adapter.clone().executor()(Cancel::detached(), request).await;
    assert_eq!(result.error, None);
    let snapshot = scheduler.snapshot("task-3").expect("the task is known");
    let phases: Vec<String> = {
        let checkpoint = snapshot.checkpoint.expect("a checkpoint landed");
        vec![checkpoint.phase.clone()]
    };
    assert!(
        phases
            .iter()
            .any(|phase| phase == "completed" || phase == "running"),
        "the worker's checkpoints validated against the contract: {phases:?}"
    );
}
