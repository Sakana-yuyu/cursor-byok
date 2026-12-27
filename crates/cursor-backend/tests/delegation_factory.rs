//! The harness factory end to end: a multitask batch started on the
//! harness runs real local workers through the whole chain — scheduler,
//! forwarding executor, auto-mode failover chain, local adapter — against
//! a provider stand-in, and the payload arrives at the stream sink.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::Response;
use cursor_backend::delegated_compaction::{SummaryEvent, SummaryProvider, SummaryRequest};
use cursor_backend::delegated_prepare::{Compiled, Compiler};
use cursor_backend::delegation_factory::{HarnessHooks, LocalHooks, build_harness};
use cursor_backend::delegation_local::ChannelSpec;
use cursor_backend::delegation_multitask::StreamSink;
use cursor_backend::delegation_runtime::RuntimeConfig;
use cursor_backend::delegation_scheduler::Config as SchedulerConfig;
use cursor_backend::executor_registry::Registry;
use cursor_backend::history::ConversationFile;
use cursor_backend::model::send::{Channel, Client, Timeouts};
use cursor_backend::model::types::{Message, StreamRequest};
use cursor_backend::supervisor_aggregate::{ReviewJob, WorkerRequest};
use cursor_backend::supervisor_coordinator::{BoxFuture, ReviewOutcome, Reviewer};
use cursor_backend::supervisor_decision::Decision;
use cursor_proto::agent::v1::AgentMode;

#[derive(Clone, Default)]
struct Upstream {
    bodies: Arc<Mutex<Vec<String>>>,
}

async fn answer(State(upstream): State<Upstream>, body: Bytes) -> Response {
    upstream
        .bodies
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&body).into_owned());
    let delta = serde_json::json!({"choices": [{"delta": {"content": "worker output"}, "finish_reason": "stop"}]});
    Response::builder()
        .status(200)
        .body(Body::from(format!("data: {delta}\n\ndata: [DONE]\n\n")))
        .unwrap()
}

async fn serve() -> (Upstream, String) {
    let upstream = Upstream::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (upstream, base)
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
            tools: Vec::new(),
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

struct AcceptReviewer;

impl Reviewer for AcceptReviewer {
    fn review<'a>(&'a self, _job: ReviewJob) -> BoxFuture<'a, ReviewOutcome> {
        Box::pin(async {
            Ok(Decision {
                kind: "accept".into(),
                reason: "fine".into(),
                summary: String::new(),
            })
        })
    }
}

#[derive(Default)]
struct TestStream {
    delivered: Mutex<Vec<(String, String)>>,
    failures: Mutex<Vec<String>>,
}

impl StreamSink for TestStream {
    fn startup_canceled(&self, _: i64) -> bool {
        false
    }

    fn parent_exec_current(&self, _: &str) -> bool {
        true
    }

    fn deliver(
        &self,
        aggregate_id: &str,
        _: &str,
        _: &str,
        _: i64,
        payload: String,
    ) -> Result<(), String> {
        self.delivered
            .lock()
            .unwrap()
            .push((aggregate_id.to_owned(), payload));
        Ok(())
    }

    fn fail_stream(&self, error: &str) {
        self.failures.lock().unwrap().push(error.to_owned());
    }
}

fn worker(id: &str) -> WorkerRequest {
    WorkerRequest {
        id: id.into(),
        prompt: format!("do {id}"),
        description: format!("worker {id}"),
        model_id: "worker-model".into(),
        // No execution mode: auto, the failover chain with the empty
        // registry falling back to the real local worker.
        ..Default::default()
    }
}

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    // Real time: the workers talk to a real TCP stand-in, which paused
    // time starves.
    for _ in 0..2000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn a_batch_runs_real_workers_through_the_assembled_harness() {
    let (_upstream, base) = serve().await;
    let template: StreamRequest = serde_json::from_value(serde_json::json!({
        "model_call_id": "x", "provider": "openai", "base_url": base,
        "model_id": "m", "conversation_id": "c",
        "messages": [{ "role": "user", "content": "x" }],
    }))
    .unwrap();
    let harness = build_harness(HarnessHooks {
        local: LocalHooks {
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
            visible: Arc::new(|_, _| {}),
            usage: Arc::new(|_| {}),
            timeouts: Timeouts::default(),
            first_event_timeout: Duration::from_secs(5),
            max_passes: 0,
        },
        cursor: Arc::new(|_, _| {
            Box::pin(async move {
                cursor_backend::delegation_scheduler::TaskResult {
                    error: Some("no client here".into()),
                    ..Default::default()
                }
            }) as BoxFuture<'static, _>
        }),
        registry: Registry::default(),
        reviewer: Arc::new(AcceptReviewer),
        failover_limit: Arc::new(|| 3),
        scheduler_config: SchedulerConfig::default(),
        runtime_config: RuntimeConfig {
            enabled: true,
            ..Default::default()
        },
    });

    let stream = Arc::new(TestStream::default());
    let started = harness.multitask.start(
        stream.clone(),
        cursor_backend::supervisor_coordinator::ExecRef {
            exec_id: "agg-1".into(),
            tool_call_id: "tool-call-1".into(),
            provider_pass: 1,
        },
        WorkerRequest::default(),
        vec![worker("w1"), worker("w2")],
        harness.config.clone(),
    );
    assert!(started.is_ok(), "the batch starts: {:?}", started.err());

    until("the batch payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;

    assert!(
        stream.failures.lock().unwrap().is_empty(),
        "nothing failed: {:?}",
        stream.failures.lock().unwrap()
    );
    let delivered = stream.delivered.lock().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&delivered[0].1).unwrap();
    assert_eq!(payload["status"], "completed");
    assert_eq!(payload["succeeded"], 2);
    let text = payload.to_string();
    assert!(
        text.contains("worker output"),
        "the real workers' text is in the payload: {text}"
    );
}
