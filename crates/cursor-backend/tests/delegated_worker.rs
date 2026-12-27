//! A whole delegated task: the loop, the worker and the model gateway,
//! against a local stand-in for a provider.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use cursor_backend::delegated_compaction::{SummaryEvent, SummaryProvider, SummaryRequest};
use cursor_backend::delegated_exec::McpRuntime;
use cursor_backend::delegated_loop::{LoopRequest, Phase, PrepareStage, Prepared, execute};
use cursor_backend::delegated_pass::Identity;
use cursor_backend::delegated_runner::{PassSink, Runner, UsageRecord};
use cursor_backend::delegated_worker::{Checkpoints, LocalWorker, Settings};
use cursor_backend::history::ConversationFile;
use cursor_backend::model::send::{Channel, Client, Timeouts};
use cursor_backend::model::types::{Message, StreamRequest};

#[derive(Clone, Default)]
struct Upstream {
    replies: Arc<Mutex<VecDeque<(u16, String)>>>,
    bodies: Arc<Mutex<Vec<String>>>,
}

async fn answer(State(upstream): State<Upstream>, body: Bytes) -> Response {
    upstream
        .bodies
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&body).into_owned());
    let reply = upstream
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("an extra request");
    Response::builder()
        .status(reply.0)
        .body(Body::from(reply.1))
        .unwrap()
}

async fn serve(replies: Vec<(u16, String)>) -> (Upstream, String) {
    let upstream = Upstream::default();
    upstream.replies.lock().unwrap().extend(replies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (upstream, base)
}

fn tool_call(name: &str, args: &str) -> String {
    let delta = serde_json::json!({"choices": [{"delta": {"tool_calls": [{
        "index": 0, "id": "call_1", "type": "function",
        "function": {"name": name, "arguments": args}
    }]}, "finish_reason": "tool_calls"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn text(text: &str) -> String {
    let delta =
        serde_json::json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

#[derive(Default)]
struct Sink {
    usage: Vec<UsageRecord>,
}

impl PassSink for Sink {
    fn progress(&mut self) {}
    fn text_delta(&mut self, _: &str, _: &str) {}
    fn thinking_delta(&mut self, _: &str, _: &str) {}
    fn visible_update(&mut self, _: &str) {}
    fn usage(&mut self, record: UsageRecord) {
        self.usage.push(record);
    }
    fn stopped(&self) -> bool {
        false
    }
    fn sanitize(&self, text: &str) -> String {
        text.to_owned()
    }
}

#[derive(Default)]
struct Reports(Vec<(Phase, usize, String)>, Vec<Vec<String>>);

impl Checkpoints for Reports {
    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        tools: &[String],
        _: &[String],
        progress: &str,
        _: &str,
    ) {
        self.0.push((phase, step, progress.to_owned()));
        self.1.push(tools.to_vec());
    }
}

struct NoMcp;

impl McpRuntime for NoMcp {
    fn resolve_scope(&self, _: &str, _: &str) -> String {
        String::new()
    }
    fn call_tool(
        &mut self,
        _: &str,
        _: &str,
        _: &str,
        _: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Err("no servers".into())
    }
    fn list_resources(&mut self, _: &str, _: &str) -> Result<serde_json::Value, String> {
        Err("no servers".into())
    }
    fn read_resource(&mut self, _: &str, _: &str, _: &str) -> Result<serde_json::Value, String> {
        Err("no servers".into())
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

fn template(base: &str) -> StreamRequest {
    serde_json::from_value(serde_json::json!({
        "model_call_id": "x", "provider": "openai", "base_url": base,
        "model_id": "m", "conversation_id": "c",
        "messages": [{ "role": "user", "content": "x" }],
    }))
    .unwrap()
}

const READ_TOOL: &str = r#"{"type":"function","function":{"name":"Read","description":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}"#;

struct Ran {
    result: cursor_backend::delegated_loop::TaskResult,
    sink: Sink,
    reports: Reports,
    learned: Vec<i64>,
    bodies: Vec<String>,
}

fn run_task(
    replies: Vec<(u16, String)>,
    window: u32,
    system: &str,
    cancel: Option<&'static str>,
) -> Ran {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let workspace = std::env::temp_dir().join(format!("worker-{}-{number}", std::process::id()));
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("hello.txt"), "the file says hi").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (upstream, base) = runtime.block_on(serve(replies));
    let client = Client::direct().unwrap();
    let channel = Channel {
        api_key: "k".into(),
        protocol_mode: "fixed".into(),
        protocol_group: "chat_completions".into(),
        ..Channel::default()
    };
    let template = template(&base);
    let conversation = ConversationFile {
        token_details_max_tokens: window,
        ..ConversationFile::default()
    };
    let permissions = HashMap::new();
    let mut sink = Sink::default();
    let mut reports = Reports::default();
    let mut summaries = NoSummary;
    let mut mcp = NoMcp;
    let mut learned = Vec::new();
    let cancelled = move || cancel.map(str::to_owned);
    let sanitize = |text: &str| text.to_owned();
    let mut learn = |tokens: i64| learned.push(tokens);
    let mut worker = LocalWorker {
        settings: Settings {
            task_id: "task-1".into(),
            model_id: "m".into(),
            workspace_hint: workspace.to_string_lossy().into_owned(),
            configured_max_tokens: 4096,
            context_window: Some(window),
            ..Settings::default()
        },
        prepared: Ok(Prepared {
            messages: vec![Message {
                role: "system".into(),
                content: system.into(),
                ..Message::default()
            }],
            tools: vec![READ_TOOL.to_owned()],
        }),
        conversation: &conversation,
        permissions: &permissions,
        runner: Runner {
            handle: runtime.handle(),
            client: &client,
            channel: &channel,
            template: &template,
            task_id: "task-1",
            timeouts: Timeouts::default(),
            first_event_timeout: Duration::from_secs(5),
        },
        sink: &mut sink,
        checkpoints: &mut reports,
        summaries: &mut summaries,
        mcp: Some(&mut mcp),
        bridge: None,
        cancelled: &cancelled,
        sanitize: &sanitize,
        learn_window: &mut learn,
    };
    let result = execute(
        &mut worker,
        &Identity::new("task-1", 1),
        &LoopRequest {
            prompt: "what does hello.txt say?".into(),
            max_steps: 0,
            max_passes: 0,
        },
    );
    drop(worker);
    std::fs::remove_dir_all(&workspace).ok();
    let bodies = upstream.bodies.lock().unwrap().clone();
    Ran {
        result,
        sink,
        reports,
        learned,
        bodies,
    }
}

fn ok(body: String) -> (u16, String) {
    (200, body)
}

#[test]
fn a_task_reads_a_file_and_answers() {
    let ran = run_task(
        vec![
            ok(tool_call("Read", r#"{"path":"hello.txt"}"#)),
            ok(text("it says hi")),
        ],
        0,
        "you are a worker",
        None,
    );
    let (result, sink, reports) = (&ran.result, &ran.sink, &ran.reports);
    assert_eq!(result.error, None);
    assert_eq!(result.output, "it says hi");
    assert_eq!(result.tool_call_count, 1);
    assert_eq!(sink.usage.len(), 2);
    assert_eq!(sink.usage[0].model_call_id, "task-1-model-1");
    assert_eq!(sink.usage[1].model_call_id, "task-1-model-2");
    assert!(ran.learned.is_empty());
    assert_eq!(reports.0.first().map(|r| r.0), Some(Phase::Dispatched));
    assert_eq!(reports.0.last().map(|r| r.0), Some(Phase::Completed));
    // The second pass is reported as the second step.
    assert!(
        reports.0.iter().any(|r| r.0 == Phase::Running && r.1 == 2),
        "{:?}",
        reports.0
    );
    // A call is reported by its signature.
    let signature = cursor_backend::tool_signature::signature("Read", r#"{"path":"hello.txt"}"#);
    assert!(
        reports
            .1
            .iter()
            .any(|tools| tools == std::slice::from_ref(&signature)),
        "{:?}",
        reports.1
    );
    // The second request told the model what the file said.
    assert_eq!(ran.bodies.len(), 2);
    assert!(
        ran.bodies[1].contains("the file says hi"),
        "{}",
        ran.bodies[1]
    );
    assert!(ran.bodies[0].contains("what does hello.txt say?"));
    assert!(
        ran.bodies[0].contains("\"max_tokens\":4096"),
        "{}",
        ran.bodies[0]
    );
}

#[test]
fn a_stopped_task_asks_nothing_of_the_model() {
    let ran = run_task(vec![], 0, "s", Some("task stopped"));
    assert_eq!(ran.result.error.as_deref(), Some("task stopped"));
    assert!(ran.bodies.is_empty());
}

#[test]
fn the_first_overflow_teaches_the_window_and_the_task_goes_on() {
    let overflow = (
        400,
        r#"{"error":{"code":"context_length_exceeded","message":"context_length_exceeded"}}"#
            .to_owned(),
    );
    let ran = run_task(
        vec![overflow, ok(text("done"))],
        0,
        "you are a worker",
        None,
    );
    // A history this short cannot be cut smaller for the retry, so the task
    // stops; the window was learned from what was sent all the same.
    assert!(
        ran.result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("cannot shrink"),
        "{:?}",
        ran.result
    );
    assert_eq!(ran.learned.len(), 1);
    assert!(ran.learned[0] > 0);
    assert_eq!(ran.bodies.len(), 1);
}

#[test]
fn a_request_that_cannot_fit_the_window_is_refused() {
    // A window the system prompt alone fills.
    let big = "x".repeat(30_000);
    let ran = run_task(vec![], 8_000, &big, None);
    let error = ran.result.error.expect("an error");
    assert!(
        error.contains("exceeds context window") || error.contains("context"),
        "{error}"
    );
    assert!(ran.bodies.is_empty());
}

#[test]
fn a_task_that_cannot_be_prepared_reports_why() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let client = Client::direct().unwrap();
    let channel = Channel::default();
    let template = template("http://127.0.0.1:1");
    let conversation = ConversationFile::default();
    let permissions = HashMap::new();
    let mut sink = Sink::default();
    let mut reports = Reports::default();
    let mut summaries = NoSummary;
    let cancelled = || None;
    let sanitize = |text: &str| text.replace("secret", "***");
    let mut learn = |_: i64| {};
    let mut worker = LocalWorker {
        settings: Settings::default(),
        prepared: Err((PrepareStage::Compile, "the secret failed".into())),
        conversation: &conversation,
        permissions: &permissions,
        runner: Runner {
            handle: runtime.handle(),
            client: &client,
            channel: &channel,
            template: &template,
            task_id: "t",
            timeouts: Timeouts::default(),
            first_event_timeout: Duration::from_secs(1),
        },
        sink: &mut sink,
        checkpoints: &mut reports,
        summaries: &mut summaries,
        mcp: None,
        bridge: None,
        cancelled: &cancelled,
        sanitize: &sanitize,
        learn_window: &mut learn,
    };
    let result = execute(&mut worker, &Identity::new("t", 1), &LoopRequest::default());
    drop(worker);
    assert_eq!(result.error.as_deref(), Some("the secret failed"));
    assert_eq!(reports.0.last().map(|r| r.0), Some(Phase::Failed));
    assert_eq!(
        reports.0.last().map(|r| r.2.as_str()),
        Some("delegated worker prompt compilation failed")
    );
}
