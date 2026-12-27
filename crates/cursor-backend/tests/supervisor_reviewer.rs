//! The provider reviewer against a local stand-in: streaming, decoding,
//! error taxonomy, and usage capture.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use cursor_backend::loop_detector::Checkpoint;
use cursor_backend::model::send::{Channel, Client};
use cursor_backend::supervisor_aggregate::{Identity, ReviewJob};
use cursor_backend::supervisor_coordinator::Reviewer;
use cursor_backend::supervisor_helpers::WorkerContract;
use cursor_backend::supervisor_reviewer::{ProviderReviewer, ReviewUsage};

fn sse_text(text: &str) -> String {
    // One delta carrying the whole text, then the finish.
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{}}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n",
        serde_json::to_string(text).unwrap()
    )
}

async fn upstream(body: String, status: u16) -> String {
    async fn answer(State((body, status)): State<(String, u16)>, _body: Bytes) -> Response {
        Response::builder()
            .status(StatusCode::from_u16(status).unwrap())
            .body(Body::from(body))
            .unwrap()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state((body, status));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

fn reviewer(base: &str, sink: Option<Arc<dyn Fn(ReviewUsage) + Send + Sync>>) -> ProviderReviewer {
    let channel = Channel {
        api_key: "test-key".into(),
        ..Channel::default()
    };
    let reviewer = ProviderReviewer::new(
        Client::direct().unwrap(),
        channel,
        base.to_owned(),
        "openai".into(),
    );
    match sink {
        Some(sink) => reviewer.with_usage_sink(sink),
        None => reviewer,
    }
}

fn job(model_id: &str) -> ReviewJob {
    ReviewJob {
        identity: Identity {
            aggregate_id: "agg-1".into(),
            logical_id: "w1".into(),
            task_id: "w1".into(),
            parent_exec: "agg-1".into(),
            provider_pass: 1,
            round: 1,
        },
        contract: WorkerContract {
            goal: "ship the feature".into(),
            round: 1,
            ..Default::default()
        },
        checkpoint: Checkpoint {
            phase: "completed".into(),
            step: 3,
            ..Default::default()
        },
        model_id: model_id.into(),
        allowed: vec!["accept".into(), "correct".into()],
        ..Default::default()
    }
}

#[tokio::test]
async fn a_valid_decision_stream_decodes() {
    let decision = r#"{"kind":"accept","reason":"work is done","summary":""}"#;
    let base = upstream(sse_text(decision), 200).await;
    let outcome = reviewer(&base, None).review(job("supervisor-model")).await;
    let decision = outcome.expect("the stream yields a decision");
    assert_eq!(decision.kind, "accept");
    assert_eq!(decision.reason, "work is done");
}

#[tokio::test]
async fn a_correction_decision_carries_its_summary() {
    let decision = r#"{"kind":"correct","reason":"off track","summary":"focus on the parser"}"#;
    let base = upstream(sse_text(decision), 200).await;
    let outcome = reviewer(&base, None).review(job("supervisor-model")).await;
    let decision = outcome.expect("the correction decodes");
    assert_eq!(decision.kind, "correct");
    assert_eq!(decision.summary, "focus on the parser");
}

#[tokio::test]
async fn garbage_output_is_a_decode_error() {
    let base = upstream(sse_text("I cannot decide"), 200).await;
    let outcome = reviewer(&base, None).review(job("supervisor-model")).await;
    let error = outcome.expect_err("non-JSON output cannot decode");
    assert!(error.contains("decode"), "got: {error}");
}

#[tokio::test]
async fn a_disallowed_kind_is_rejected() {
    let decision = r#"{"kind":"escalate","reason":"beyond me","summary":""}"#;
    let base = upstream(sse_text(decision), 200).await;
    let outcome = reviewer(&base, None).review(job("supervisor-model")).await;
    let error = outcome.expect_err("escalate is not in the allowed set");
    assert!(error.contains("not allowed"), "got: {error}");
}

#[tokio::test]
async fn a_provider_failure_is_an_error_outcome() {
    let base = upstream("upstream exploded".into(), 500).await;
    let outcome = reviewer(&base, None).review(job("supervisor-model")).await;
    assert!(outcome.is_err(), "a broken upstream fails the review");
}

#[tokio::test]
async fn a_missing_model_is_unavailable_before_any_stream() {
    let base = upstream(sse_text("{}"), 200).await;
    let outcome = reviewer(&base, None).review(job("")).await;
    let error = outcome.expect_err("no model id, no stream");
    assert!(error.contains("model is required"), "got: {error}");
}

#[tokio::test]
async fn usage_is_reported_to_the_sink() {
    let decision = r#"{"kind":"accept","reason":"fine","summary":""}"#;
    let base = upstream(sse_text(decision), 200).await;
    let records: Arc<Mutex<Vec<ReviewUsage>>> = Arc::new(Mutex::new(Vec::new()));
    let capture = records.clone();
    let sink: Arc<dyn Fn(ReviewUsage) + Send + Sync> =
        Arc::new(move |usage| capture.lock().unwrap().push(usage));
    let outcome = reviewer(&base, Some(sink))
        .review(job("supervisor-model"))
        .await;
    assert!(outcome.is_ok());
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 1, "one review, one usage record");
    assert_eq!(records[0].status, "completed");
    assert_eq!(records[0].task_id, "w1");
    assert!(records[0].request_id.contains("agg-1-supervisor-request-"));
}
