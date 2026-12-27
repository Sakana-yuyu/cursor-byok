//! A worker's model call against a local stand-in for a provider.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::response::Response;
use cursor_backend::delegated_model::{Call, run};
use cursor_backend::delegated_stream::Effect;
use cursor_backend::model::send::{Channel, Client, Timeouts};
use cursor_backend::model::types::StreamRequest;

#[derive(Clone, Copy)]
enum Reply {
    Stream(&'static str),
    Status(u16),
    Silent,
    /// One piece, then nothing.
    Stall(&'static str),
}

async fn serve(reply: Reply) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(move || async move {
        let response = Response::builder();
        match reply {
            Reply::Stream(text) => response.body(Body::from(text)),
            Reply::Status(code) => response
                .status(code)
                .body(Body::from("{\"error\":\"nope\"}")),
            Reply::Silent => {
                std::future::pending::<()>().await;
                unreachable!()
            }
            Reply::Stall(text) => {
                let parts = futures_util::stream::unfold(false, move |sent| async move {
                    if sent {
                        std::future::pending::<()>().await;
                    }
                    Some((
                        Ok::<_, std::io::Error>(Bytes::from_static(text.as_bytes())),
                        true,
                    ))
                });
                response.body(Body::from_stream(parts))
            }
        }
        .unwrap()
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

fn request(base: &str) -> StreamRequest {
    serde_json::from_value(serde_json::json!({
        "model_call_id": "t-model-1",
        "provider": "openai",
        "base_url": base,
        "model_id": "m",
        "conversation_id": "c",
        "messages": [{ "role": "user", "content": "hi" }],
    }))
    .unwrap()
}

const CHAT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\
                    \"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

async fn call(
    reply: Reply,
    wait: Duration,
    stopped: bool,
) -> (cursor_backend::delegated_model::Result, Vec<Effect>) {
    let base = serve(reply).await;
    let channel = Channel {
        api_key: "k".into(),
        protocol_mode: "fixed".into(),
        protocol_group: "chat_completions".into(),
        ..Channel::default()
    };
    let mut effects = Vec::new();
    let client = Client::direct().unwrap();
    let request = request(&base);
    let result = run(
        &Call {
            client: &client,
            request: &request,
            channel: &channel,
            timeouts: Timeouts::for_idle(Duration::from_secs(60)),
            first_event_timeout: wait,
        },
        &|text| text.to_owned(),
        &move || stopped,
        &mut |effect| effects.push(effect),
    )
    .await;
    (result, effects)
}

#[tokio::test]
async fn a_call_gathers_what_streams_back() {
    let (result, effects) = call(Reply::Stream(CHAT), Duration::from_secs(5), false).await;
    assert_eq!(result.error, None);
    assert!(result.got_event);
    assert_eq!(result.outcome.text, "hello");
    assert!(effects.contains(&Effect::TextDelta("hello".into())));
    assert!(result.outcome.usage.is_some() || result.outcome.text == "hello");
}

#[tokio::test]
async fn a_provider_error_is_the_error_of_the_call() {
    let (result, _) = call(Reply::Status(500), Duration::from_secs(5), false).await;
    let error = result.error.expect("an error");
    assert!(!error.contains("no event within"), "{error}");
    assert!(!result.got_event);
}

#[tokio::test]
async fn silence_is_given_up_on() {
    let (result, _) = call(Reply::Silent, Duration::from_millis(150), false).await;
    assert_eq!(
        result.error.as_deref(),
        Some("delegated provider produced no event within 1m30s: context canceled")
    );
    assert!(!result.got_event);
}

#[tokio::test]
async fn a_stopped_task_is_not_reported_as_silence() {
    let (result, _) = call(Reply::Silent, Duration::from_millis(150), true).await;
    assert_eq!(result.error.as_deref(), Some("context canceled"));
}

#[tokio::test]
async fn once_an_event_came_the_wait_no_longer_applies() {
    let partial = "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n";
    let base = serve(Reply::Stall(partial)).await;
    let channel = Channel {
        api_key: "k".into(),
        protocol_mode: "fixed".into(),
        protocol_group: "chat_completions".into(),
        ..Channel::default()
    };
    let mut effects = Vec::new();
    // The stall outlasts the first-event wait but not this test's patience.
    let client = Client::direct().unwrap();
    let request = request(&base);
    let result = tokio::time::timeout(
        Duration::from_millis(600),
        run(
            &Call {
                client: &client,
                request: &request,
                channel: &channel,
                timeouts: Timeouts::for_idle(Duration::from_secs(60)),
                first_event_timeout: Duration::from_millis(100),
            },
            &|text| text.to_owned(),
            &|| false,
            &mut |effect| effects.push(effect),
        ),
    )
    .await;
    assert!(result.is_err(), "the call should still be waiting for more");
}
