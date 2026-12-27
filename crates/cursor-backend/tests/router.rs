use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::model::channel::{Bound, ResolvedChannel, bind};
use cursor_backend::model::messages;
use cursor_backend::model::router::{Provider, Resolver, RouteError, Router};
use cursor_backend::model::send::{SendError, Timeouts};
use cursor_backend::model::types::{ModelEvent, StreamRequest};
use serde_json::{Value, json};
use tokio::time::Instant;

/// A plain client, built after the sender has set up TLS.
fn http() -> reqwest::Client {
    cursor_backend::model::send::Client::direct().unwrap();
    reqwest::Client::new()
}

#[tokio::test]
async fn channel_binding_matches_go() {
    let http = http();
    for (number, line) in include_str!("golden/model_router.jsonl")
        .lines()
        .enumerate()
    {
        let case: Value = serde_json::from_str(line).unwrap();
        let mut recorded = case["request"].clone();
        if recorded["messages"].is_null() {
            recorded["messages"] = json!([]);
        }
        let request: StreamRequest = serde_json::from_value(recorded).unwrap();
        let channel: ResolvedChannel = serde_json::from_value(case["channel"].clone()).unwrap();
        assert_eq!(channel.fingerprint(), case["fingerprint"], "case {number}");

        let bound = bind(&request, &channel);
        let resolved = serde_json::to_value(&bound.request).unwrap();
        for (key, expected) in case["resolved"].as_object().unwrap() {
            assert_eq!(&resolved[key], expected, "case {number}: {key}: {line}");
        }
        let transport = json!({
            "openai_endpoint": bound.channel.openai_endpoint,
            "protocol_group": bound.channel.protocol_group,
            "protocol_mode": bound.channel.protocol_mode,
            "api_key": bound.channel.api_key,
            "custom_headers_json": bound.channel.custom_headers_json,
            "anthropic_auth_mode": bound.channel.anthropic_auth_mode,
        });
        assert_eq!(transport, case["transport"], "case {number}: {line}");

        let mut tidied = messages::sanitize(&request.messages);
        messages::placeholder_images(&mut tidied, &bound.request.provider_model_id, &http).await;
        let expected: Vec<cursor_backend::model::types::Message> =
            serde_json::from_value(case["messages"].clone()).unwrap();
        assert_eq!(
            serde_json::to_value(tidied).unwrap(),
            serde_json::to_value(expected).unwrap(),
            "case {number}: {line}"
        );
    }
}

/// What the stand-in provider does on one call.
enum Reply {
    Answer,
    Fail(u16),
    FailAfterOutput,
    Silence,
}

#[derive(Default)]
struct Script {
    replies: VecDeque<Reply>,
    /// Channel URL, provider and idle timeout of each call.
    calls: Vec<(String, String, Duration, Instant)>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Script>>);

impl Fake {
    fn script(&self, replies: impl IntoIterator<Item = Reply>) {
        self.0.lock().unwrap().replies.extend(replies);
    }

    fn hosts(&self) -> Vec<String> {
        let script = self.0.lock().unwrap();
        script.calls.iter().map(|c| c.0.clone()).collect()
    }
}

impl Provider for Fake {
    async fn stream(
        &self,
        bound: &Bound,
        timeouts: Timeouts,
        sink: &mut (dyn FnMut(ModelEvent) + Send),
    ) -> Result<(), SendError> {
        let reply = {
            let mut script = self.0.lock().unwrap();
            script.calls.push((
                bound.request.base_url.clone(),
                bound.request.provider.clone(),
                timeouts.idle,
                Instant::now(),
            ));
            script.replies.pop_front().unwrap_or(Reply::Answer)
        };
        match reply {
            Reply::Answer => {
                sink(ModelEvent::TextDelta("ok".into()));
                Ok(())
            }
            Reply::Fail(status) => Err(failure(status)),
            Reply::FailAfterOutput => {
                sink(ModelEvent::TextDelta("part".into()));
                Err(failure(500))
            }
            Reply::Silence => Err(SendError::IdleTimeout(timeouts.idle)),
        }
    }
}

fn failure(status: u16) -> SendError {
    SendError::Status {
        status,
        message: format!("status={status}"),
        body: String::new(),
        retry_after: None,
    }
}

struct Channels(Vec<ResolvedChannel>);

impl Resolver for Channels {
    fn channels(&self, _: &str) -> Result<Vec<ResolvedChannel>, String> {
        Ok(self.0.clone())
    }
}

fn channel(name: &str) -> ResolvedChannel {
    ResolvedChannel {
        id: name.into(),
        provider: "openai".into(),
        base_url: name.into(),
        model: "gpt-5".into(),
        ..Default::default()
    }
}

fn router(names: &[&str]) -> (Router<Fake>, Fake) {
    let fake = Fake::default();
    let channels = Channels(names.iter().map(|name| channel(name)).collect());
    let router = Router::new(fake.clone(), Arc::new(channels), http());
    (router, fake)
}

async fn run(router: &Router<Fake>, conversation: &str) -> (Result<(), RouteError>, usize) {
    let request = StreamRequest {
        model_id: "m".into(),
        conversation_id: conversation.into(),
        ..Default::default()
    };
    let mut events = 0;
    let result = router
        .stream(&request, Duration::ZERO, |_, _| events += 1)
        .await;
    (result, events)
}

#[tokio::test(start_paused = true)]
async fn fails_over_and_keeps_the_failed_channel_aside() {
    let (router, fake) = router(&["a", "b"]);
    fake.script([Reply::Fail(500)]);
    assert!(run(&router, "").await.0.is_ok());
    assert!(run(&router, "").await.0.is_ok());
    assert_eq!(fake.hosts(), ["a", "b", "b"]);
    // The cooldown lasts a minute.
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(run(&router, "").await.0.is_ok());
    assert_eq!(fake.hosts().last().unwrap(), "a");
}

#[tokio::test(start_paused = true)]
async fn a_conversation_stays_on_the_channel_that_answered() {
    let (router, fake) = router(&["a", "b"]);
    fake.script([Reply::Fail(503)]);
    assert!(run(&router, "c1").await.0.is_ok());
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(run(&router, "c1").await.0.is_ok());
    assert!(run(&router, "c2").await.0.is_ok());
    assert_eq!(fake.hosts(), ["a", "b", "b", "a"]);
}

#[tokio::test(start_paused = true)]
async fn a_permanent_error_is_not_repeated() {
    let (router, fake) = router(&["a"]);
    fake.script([Reply::Fail(400)]);
    let (result, _) = run(&router, "").await;
    assert_eq!(result.unwrap_err().to_string(), "status=400");
    assert_eq!(fake.hosts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_passing_error_backs_off_within_the_budget() {
    let (router, fake) = router(&["a"]);
    fake.script(std::iter::repeat_with(|| Reply::Fail(502)).take(10));
    let started = Instant::now();
    assert!(run(&router, "").await.0.is_err());
    // Waits of 1, 2, 5, 10 and 20 seconds.
    assert_eq!(fake.hosts().len(), 6);
    assert_eq!(started.elapsed().as_secs(), 38);
}

#[tokio::test(start_paused = true)]
async fn output_already_sent_is_never_replayed() {
    let (router, fake) = router(&["a", "b"]);
    fake.script([Reply::FailAfterOutput]);
    let (result, events) = run(&router, "").await;
    assert!(matches!(
        result,
        Err(RouteError::Send { source, .. }) if matches!(*source, SendError::Interrupted(_))
    ));
    assert_eq!((events, fake.hosts().len()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_silent_provider_is_retried_twice_with_a_shorter_wait() {
    let (router, fake) = router(&["a"]);
    fake.script([Reply::Silence, Reply::Silence, Reply::Silence]);
    assert!(run(&router, "").await.0.is_err());
    let script = fake.0.lock().unwrap();
    let idle: Vec<u64> = script.calls.iter().map(|c| c.2.as_secs()).collect();
    assert_eq!(idle, [90, 45, 45]);
}

#[tokio::test(start_paused = true)]
async fn a_missing_model_is_explained() {
    let (router, fake) = router(&["a", "b"]);
    fake.script([Reply::Fail(404)]);
    let (result, _) = run(&router, "").await;
    assert!(result.unwrap_err().to_string().contains("\"m\" not found"));
    // As in Go: without a cooldown the same channel is selected again.
    assert_eq!(fake.hosts(), ["a"]);
}

#[tokio::test(start_paused = true)]
async fn claude_falls_back_to_the_openai_protocol() {
    let fake = Fake::default();
    let mut claude = channel("a");
    claude.model = "claude-opus-4-1".into();
    let router = Router::new(fake.clone(), Arc::new(Channels(vec![claude])), http());
    fake.script([Reply::Fail(404)]);
    assert!(run(&router, "").await.0.is_ok());
    let script = fake.0.lock().unwrap();
    let providers: Vec<&str> = script.calls.iter().map(|c| c.1.as_str()).collect();
    assert_eq!(providers, ["anthropic", "openai"]);
}

#[tokio::test(start_paused = true)]
async fn a_full_key_is_waited_for_and_then_reported_busy() {
    struct Holding(Fake, Arc<tokio::sync::Notify>);
    impl Provider for Holding {
        async fn stream(
            &self,
            bound: &Bound,
            timeouts: Timeouts,
            sink: &mut (dyn FnMut(ModelEvent) + Send),
        ) -> Result<(), SendError> {
            self.0.stream(bound, timeouts, sink).await?;
            if bound.request.base_url == "a" {
                self.1.notified().await;
            }
            Ok(())
        }
    }

    let fake = Fake::default();
    let release = Arc::new(tokio::sync::Notify::new());
    let mut limited = channel("a");
    limited.max_concurrency_per_key = 1;
    let router = Arc::new(Router::new(
        Holding(fake.clone(), release.clone()),
        Arc::new(Channels(vec![limited, channel("b")])),
        http(),
    ));
    let request = StreamRequest {
        model_id: "m".into(),
        ..Default::default()
    };
    let first = tokio::spawn({
        let (router, request) = (router.clone(), request.clone());
        async move { router.stream(&request, Duration::ZERO, |_, _| {}).await }
    });
    while fake.hosts().is_empty() {
        tokio::task::yield_now().await;
    }
    let started = Instant::now();
    let second = router.stream(&request, Duration::ZERO, |_, _| {}).await;
    // As in Go: being busy is no cooldown, so the other channel is not tried.
    assert!(matches!(second, Err(RouteError::Busy)));
    assert_eq!(started.elapsed().as_secs(), 30);
    assert_eq!(fake.hosts(), ["a"]);
    release.notify_one();
    first.await.unwrap().unwrap();
}
