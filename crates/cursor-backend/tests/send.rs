//! Sending against a local stand-in for a provider.

use std::collections::VecDeque;
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use cursor_backend::model::send::{Channel, Client, SendError, Timeouts};
use cursor_backend::model::types::{ModelEvent, StreamRequest};

/// What the stand-in answers to one request.
enum Reply {
    Stream(&'static str),
    Status(u16, &'static str),
    /// Sends this much, then fails the connection.
    Cut(&'static str),
    /// Sends this much, then nothing.
    Stall(&'static str),
}

#[derive(Clone)]
struct Received {
    path: String,
    headers: HeaderMap,
    body: String,
}

#[derive(Clone, Default)]
struct Upstream {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    received: Arc<Mutex<Vec<Received>>>,
}

async fn answer(
    State(upstream): State<Upstream>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = if headers.contains_key("content-encoding") {
        let mut text = String::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_string(&mut text)
            .unwrap();
        text
    } else {
        String::from_utf8(body.to_vec()).unwrap()
    };
    upstream.received.lock().unwrap().push(Received {
        path: uri.path().into(),
        headers,
        body,
    });
    let reply = upstream.replies.lock().unwrap().pop_front();
    let response = Response::builder();
    match reply.expect("an unexpected extra request") {
        Reply::Stream(text) => response.body(Body::from(text)),
        Reply::Status(status, text) => response
            .status(StatusCode::from_u16(status).unwrap())
            .header("retry-after", "7")
            .body(Body::from(text)),
        Reply::Cut(text) => {
            let parts = futures_util::stream::unfold(0, move |step| async move {
                match step {
                    0 => Some((Ok(Bytes::from_static(text.as_bytes())), 1)),
                    1 => {
                        // Lets the first part reach the client before failing.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Some((Err(std::io::Error::other("cut")), 2))
                    }
                    _ => None,
                }
            });
            response.body(Body::from_stream(parts))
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
}

async fn upstream(replies: impl IntoIterator<Item = Reply>) -> (Upstream, String) {
    let upstream = Upstream::default();
    upstream.replies.lock().unwrap().extend(replies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (upstream, base)
}

fn request(provider: &str, base_url: &str) -> StreamRequest {
    serde_json::from_value(serde_json::json!({
        "model_call_id": "call-1",
        "provider": provider,
        "base_url": base_url,
        "model_id": "m",
        "conversation_id": "conversation",
        "messages": [{ "role": "user", "content": "hi" }],
    }))
    .unwrap()
}

fn channel() -> Channel {
    Channel {
        api_key: "test-key".into(),
        ..Channel::default()
    }
}

async fn run(
    request: &StreamRequest,
    channel: &Channel,
    timeouts: Timeouts,
) -> (Vec<ModelEvent>, Result<(), SendError>) {
    let mut events = Vec::new();
    let result = Client::direct()
        .unwrap()
        .stream(request, channel, timeouts, |event| events.push(event))
        .await;
    (events, result)
}

fn text_of(events: &[ModelEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

const CHAT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\
                    \"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const MESSAGE: &str = "event: message_start\ndata: {\"message\":{}}\n\n\
                       event: content_block_delta\n\
                       data: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"a\"}}\n\n\
                       event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
                       event: message_stop\ndata: {}\n\n";
const PARTIAL: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n";

#[tokio::test]
async fn sends_each_protocol_with_its_credentials() {
    // No newline after the last line.
    let gemini = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"g\"}]},\
                  \"finishReason\":\"STOP\"}]}";
    let responses = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"r\"}\r\n\r\n\
                     data: {\"type\":\"response.completed\",\"response\":{}}\r\n\r\n";
    let (server, base) = upstream([
        Reply::Stream(CHAT),
        Reply::Stream(responses),
        Reply::Stream(MESSAGE),
        Reply::Stream(gemini),
    ])
    .await;

    let mut texts = Vec::new();
    for (provider, group) in [
        ("openai", "chat_completions"),
        ("openai", "responses"),
        ("anthropic", ""),
        ("gemini", ""),
    ] {
        let channel = Channel {
            protocol_mode: "fixed".into(),
            protocol_group: group.into(),
            ..channel()
        };
        let request = request(provider, &base);
        let (events, result) = run(&request, &channel, Timeouts::default()).await;
        result.unwrap_or_else(|e| panic!("{provider} {group}: {e}"));
        assert!(matches!(
            events.last(),
            Some(ModelEvent::TurnFinished { .. })
        ));
        texts.push(text_of(&events));
    }
    assert_eq!(texts, ["hello", "r", "a", "g"]);

    let received = server.received.lock().unwrap();
    assert_eq!(received[0].path, "/v1/chat/completions");
    assert_eq!(received[0].headers["authorization"], "Bearer test-key");
    assert_eq!(received[1].path, "/v1/responses");
    assert_eq!(received[2].path, "/v1/messages");
    assert_eq!(received[2].headers["x-api-key"], "test-key");
    assert_eq!(received[2].headers["authorization"], "Bearer test-key");
    assert_eq!(received[2].headers["anthropic-version"], "2023-06-01");
    assert!(received[3].path.ends_with(":streamGenerateContent"));
    assert_eq!(received[3].headers["x-goog-api-key"], "test-key");
}

#[tokio::test]
async fn custom_headers_replace_generated_credentials() {
    let (server, base) = upstream([Reply::Status(401, "")]).await;
    let channel = Channel {
        custom_headers_enabled: true,
        custom_headers_json: r#"{"Authorization":"Token mine","X-Team":"a"}"#.into(),
        ..channel()
    };
    let (_, result) = run(&request("anthropic", &base), &channel, Timeouts::default()).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "anthropic adapter status=401"
    );
    let received = server.received.lock().unwrap();
    assert_eq!(received[0].headers["authorization"], "Token mine");
    assert_eq!(received[0].headers["x-team"], "a");
    assert!(!received[0].headers.contains_key("x-api-key"));
}

#[tokio::test]
async fn a_refusal_carries_its_message_and_is_not_retried() {
    let (server, base) =
        upstream([Reply::Status(429, r#"{"error":{"message":" slow down "}}"#)]).await;
    let (_, result) = run(&request("openai", &base), &channel(), Timeouts::default()).await;
    let SendError::Status {
        status,
        message,
        retry_after,
        ..
    } = result.unwrap_err()
    else {
        panic!("expected a status error");
    };
    assert_eq!(status, 429);
    assert_eq!(message, "openai adapter status=429 body=slow down");
    assert_eq!(retry_after, Some(Duration::from_secs(7)));
    assert_eq!(server.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_oversized_body_is_sent_again_compressed() {
    let (server, base) = upstream([Reply::Status(413, ""), Reply::Stream(CHAT)]).await;
    let (events, result) = run(&request("openai", &base), &channel(), Timeouts::default()).await;
    result.unwrap();
    assert_eq!(text_of(&events), "hello");
    let received = server.received.lock().unwrap();
    assert_eq!(received[1].headers["content-encoding"], "gzip");
    assert_eq!(received[0].body, received[1].body);
}

#[tokio::test]
async fn a_long_cache_key_is_shortened_once() {
    let refusal = r#"{"error":{"message":"prompt_cache_key: maximum length is 16"}}"#;
    let (server, base) = upstream([Reply::Status(400, refusal), Reply::Status(400, refusal)]).await;
    let (_, result) = run(&request("openai", &base), &channel(), Timeouts::default()).await;
    assert!(matches!(result, Err(SendError::Status { status: 400, .. })));
    let keys: Vec<usize> = server
        .received
        .lock()
        .unwrap()
        .iter()
        .map(|received| {
            let body: serde_json::Value = serde_json::from_str(&received.body).unwrap();
            body["prompt_cache_key"].as_str().unwrap().len()
        })
        .collect();
    assert_eq!(keys.len(), 2);
    assert!(keys[0] > 16 && keys[1] <= 16, "{keys:?}");
}

#[tokio::test]
async fn a_drop_before_any_output_reconnects() {
    let (server, base) =
        upstream([Reply::Stream(""), Reply::Cut(""), Reply::Stream(MESSAGE)]).await;
    let (events, result) = run(
        &request("anthropic", &base),
        &channel(),
        Timeouts::default(),
    )
    .await;
    result.unwrap();
    assert_eq!(text_of(&events), "a");
    assert_eq!(server.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn reconnecting_gives_up() {
    let (server, base) = upstream([Reply::Stream(""), Reply::Stream(""), Reply::Stream("")]).await;
    let (_, result) = run(
        &request("anthropic", &base),
        &channel(),
        Timeouts::default(),
    )
    .await;
    assert!(matches!(result, Err(SendError::ReconnectsExhausted(_))));
    assert_eq!(server.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_drop_after_output_is_never_retried() {
    let (server, base) = upstream([Reply::Cut(PARTIAL)]).await;
    let (events, result) = run(&request("openai", &base), &channel(), Timeouts::default()).await;
    assert_eq!(text_of(&events), "hel");
    assert!(matches!(result, Err(SendError::Interrupted(_))));
    assert_eq!(server.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn hosted_tools_are_not_replayed() {
    let (server, base) = upstream([Reply::Stream("")]).await;
    let mut request = request("anthropic", &base);
    request.tools = vec![r#"{"type":"function","function":{"name":"web_search"}}"#.into()];
    let (_, result) = run(&request, &channel(), Timeouts::default()).await;
    assert!(matches!(result, Err(SendError::ReplayUnsafe { .. })));
    assert_eq!(server.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn silence_times_out() {
    let (_, base) = upstream([Reply::Stall(PARTIAL)]).await;
    let timeouts = Timeouts {
        idle: Duration::from_millis(200),
        chunk: Duration::from_secs(5),
    };
    let (events, result) = run(&request("openai", &base), &channel(), timeouts).await;
    assert_eq!(text_of(&events), "hel");
    let Err(SendError::Interrupted(cause)) = result else {
        panic!("expected an interrupted stream");
    };
    assert!(matches!(*cause, SendError::IdleTimeout(_)));
}

#[test]
fn timeouts_follow_the_configured_idle_time() {
    let secs = Duration::from_secs;
    let timeouts = |idle| Timeouts::for_idle(secs(idle));
    assert_eq!(
        timeouts(0),
        Timeouts {
            idle: secs(90),
            chunk: secs(30)
        }
    );
    assert_eq!(
        timeouts(5),
        Timeouts {
            idle: secs(30),
            chunk: secs(30)
        }
    );
    assert_eq!(
        timeouts(600),
        Timeouts {
            idle: secs(600),
            chunk: secs(150)
        }
    );
}

#[tokio::test]
async fn a_request_over_the_window_is_never_sent() {
    let (server, base) = upstream([]).await;
    let mut request = request("openai", &base);
    request.context_window_tokens = 100;
    let (_, result) = run(&request, &channel(), Timeouts::default()).await;
    assert!(matches!(result, Err(SendError::Budget(_))));
    assert!(server.received.lock().unwrap().is_empty());
}
