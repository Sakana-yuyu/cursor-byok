//! A worker's pass as the loop asks for it, against a local provider.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use cursor_backend::delegated_pass::PassView;
use cursor_backend::delegated_runner::{PassSink, Runner, UsageRecord};
use cursor_backend::model::send::{Channel, Client, Timeouts};
use cursor_backend::model::types::{Message, StreamRequest};

#[derive(Default)]
struct Sink {
    progress: usize,
    texts: Vec<(String, String)>,
    visible: Vec<String>,
    usage: Vec<UsageRecord>,
    stopped: bool,
}

impl PassSink for Sink {
    fn progress(&mut self) {
        self.progress += 1;
    }
    fn text_delta(&mut self, model_call_id: &str, text: &str) {
        self.texts.push((model_call_id.into(), text.into()));
    }
    fn thinking_delta(&mut self, _: &str, _: &str) {}
    fn visible_update(&mut self, text: &str) {
        self.visible.push(text.into());
    }
    fn usage(&mut self, record: UsageRecord) {
        self.usage.push(record);
    }
    fn stopped(&self) -> bool {
        self.stopped
    }
    fn sanitize(&self, text: &str) -> String {
        text.replace("secret", "***")
    }
}

const CHAT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"a secret hello\"},\
                    \"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

fn template(base: &str) -> StreamRequest {
    serde_json::from_value(serde_json::json!({
        "model_call_id": "ignored",
        "provider": "openai",
        "base_url": base,
        "model_id": "m",
        "conversation_id": "c",
        "messages": [{ "role": "user", "content": "ignored" }],
    }))
    .unwrap()
}

fn view() -> PassView {
    PassView {
        messages: vec![Message {
            role: "user".into(),
            content: "do it".into(),
            ..Message::default()
        }],
        ..PassView::default()
    }
}

async fn server(status: u16, body: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(move || async move {
        Response::builder()
            .status(status)
            .body(Body::from(body))
            .unwrap()
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

fn channel() -> Channel {
    Channel {
        api_key: "k".into(),
        protocol_mode: "fixed".into(),
        protocol_group: "chat_completions".into(),
        ..Channel::default()
    }
}

#[test]
fn a_pass_runs_and_is_recorded() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let base = runtime.block_on(server(200, CHAT));
    let client = Client::direct().unwrap();
    let channel = channel();
    let template = template(&base);
    let runner = Runner {
        handle: runtime.handle(),
        client: &client,
        channel: &channel,
        template: &template,
        task_id: "task-1",
        timeouts: Timeouts::default(),
        first_event_timeout: Duration::from_secs(5),
    };
    let request = runner.request(&view(), &["{\"type\":\"function\"}".to_owned()], 2, 777, 1);
    assert_eq!(request.model_call_id, "task-1-model-2");
    assert_eq!(request.max_tokens, 777);
    assert_eq!(request.stable_message_count, 1);
    assert_eq!(request.messages[0].content, "do it");
    assert_eq!(request.tools.len(), 1);

    let mut sink = Sink::default();
    let (outcome, error) = runner.run_pass(&mut sink, &request);
    assert_eq!(error, None);
    assert_eq!(outcome.text, "a secret hello");
    assert!(sink.progress > 0);
    assert_eq!(
        sink.texts,
        vec![("task-1-model-2".to_owned(), "a secret hello".to_owned())]
    );
    // The final text goes out as a progress line, cleaned.
    assert_eq!(sink.visible, vec!["a *** hello".to_owned()]);
    assert_eq!(sink.usage.len(), 1);
    assert_eq!(sink.usage[0].status, "completed");
    assert_eq!(sink.usage[0].model_call_id, "task-1-model-2");
    assert_eq!(sink.usage[0].error_text, "");
}

#[test]
fn a_failed_pass_is_recorded_as_a_provider_error() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let base = runtime.block_on(server(500, "{\"error\":\"boom\"}"));
    let client = Client::direct().unwrap();
    let channel = channel();
    let template = template(&base);
    let runner = Runner {
        handle: runtime.handle(),
        client: &client,
        channel: &channel,
        template: &template,
        task_id: "t",
        timeouts: Timeouts::default(),
        first_event_timeout: Duration::from_secs(5),
    };
    let request = runner.request(&view(), &[], 1, 100, 0);
    let mut sink = Sink::default();
    let (outcome, error) = runner.run_pass(&mut sink, &request);
    let error = error.expect("an error");
    assert_eq!(outcome.text, "");
    assert_eq!(sink.usage.len(), 1);
    assert_eq!(sink.usage[0].status, "provider_error");
    assert_eq!(sink.usage[0].error_text, error);
}

#[test]
fn silence_is_only_blamed_on_the_provider_while_the_task_runs() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let base = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().fallback(|| async {
            std::future::pending::<()>().await;
            Response::new(Body::empty())
        });
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        base
    });
    let client = Client::direct().unwrap();
    let channel = channel();
    let template = template(&base);
    let runner = Runner {
        handle: runtime.handle(),
        client: &client,
        channel: &channel,
        template: &template,
        task_id: "t",
        timeouts: Timeouts::default(),
        first_event_timeout: Duration::from_millis(100),
    };
    let request = runner.request(&view(), &[], 1, 100, 0);
    for (stopped, blamed) in [(false, true), (true, false)] {
        let mut sink = Sink {
            stopped,
            ..Sink::default()
        };
        let (_, error) = runner.run_pass(&mut sink, &request);
        assert_eq!(
            error.unwrap().contains("produced no event"),
            blamed,
            "stopped={stopped}"
        );
    }
}
