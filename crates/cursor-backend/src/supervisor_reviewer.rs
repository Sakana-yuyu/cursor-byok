//! The production supervisor reviewer (Go `supervisorProviderAdapter`):
//! executes review passes as one-shot model streams and decodes the verdict.
//!
//! The adapter is deliberately small because the heavy lifting already lives
//! elsewhere — prompts and decoding in [`crate::supervisor_decision`],
//! sanitizing in [`crate::delegation_sanitize`], HTTP in
//! [`crate::model::send`]. What remains is the wiring: sanitize the review
//! input, stream the two messages with the review timeout, accumulate the
//! text, capture usage, and map failures onto the review error taxonomy.
//!
//! Channel resolution — which credentials and endpoint the supervisor model
//! uses — is constructor-injected; the service layer that owns provider
//! configuration is a later port. Usage persistence rides the optional sink
//! callback: Go writes a standalone usage record per review and ignores
//! persistence failures, so the sink here is fire-and-forget by design.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::delegation_sanitize::sanitize_text;
use crate::model::send::{Channel, Client, Timeouts};
use crate::model::types::{Message, ModelEvent, StreamRequest, Usage};
use crate::supervisor_aggregate::ReviewJob;
use crate::supervisor_coordinator::{BoxFuture, ReviewOutcome, Reviewer};
use crate::supervisor_decision::{Decision, bounded_error, decode, review_prompt, system_prompt};

/// Go `supervisorReviewTimeout`.
pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(45);
/// Go `supervisorReviewMaxOutputTokens`.
pub const REVIEW_MAX_OUTPUT_TOKENS: i64 = 2048;

/// The usage a review pass consumed (Go's `turnUsageSnapshot` slice the
/// adapter persists). Persisted best-effort; never fails the review.
#[derive(Clone, Debug, Default)]
pub struct ReviewUsage {
    pub request_id: String,
    pub model_call_id: String,
    pub task_id: String,
    pub role: String,
    pub model: String,
    pub status: String,
    pub error: String,
    pub usage: Usage,
}

/// Streams reviews through one provider channel.
pub struct ProviderReviewer {
    client: Client,
    channel: Channel,
    base_url: String,
    provider: String,
    usage_sink: Option<Arc<dyn Fn(ReviewUsage) + Send + Sync>>,
    sequence: AtomicU64,
}

impl ProviderReviewer {
    pub fn new(client: Client, channel: Channel, base_url: String, provider: String) -> Self {
        ProviderReviewer {
            client,
            channel,
            base_url,
            provider,
            usage_sink: None,
            sequence: AtomicU64::new(0),
        }
    }

    /// Records each review's usage (Go `upsertStandaloneUsageSnapshot`;
    /// persistence errors are swallowed there, so the callback must not
    /// panic and its result is ignored).
    pub fn with_usage_sink(mut self, sink: Arc<dyn Fn(ReviewUsage) + Send + Sync>) -> Self {
        self.usage_sink = Some(sink);
        self
    }
}

/// The sanitized decision input as the prompt builder wants it (Go
/// `sanitizeSupervisorReviewInput` plus the input construction in
/// `reviewTask`).
fn review_input(job: &ReviewJob) -> crate::supervisor_decision::ReviewInput {
    let workspace = job.contract.workspace_hint.trim();
    let sanitize = |value: &str| sanitize_text(value, workspace);
    let issue = job.issue.as_ref().map(|issue| {
        (
            issue.code.trim().to_owned(),
            sanitize(&issue.summary).trim().to_owned(),
        )
    });
    crate::supervisor_decision::ReviewInput {
        aggregate_id: job.identity.aggregate_id.clone(),
        task_id: job.identity.task_id.clone(),
        parent_exec_id: job.identity.parent_exec.clone(),
        provider_pass: job.identity.provider_pass,
        model_name: sanitize(&job.snapshot.model_name),
        model_id: sanitize(&job.snapshot.model_id),
        model_group_id: job.snapshot.model_group_id.trim().to_owned(),
        status: job.snapshot.status.clone(),
        round: job.contract.round,
        goal: sanitize(&job.contract.goal),
        scope: sanitize(&job.contract.scope),
        role: sanitize(&job.contract.role),
        expected_output: sanitize(&job.contract.expected_output),
        done_criteria: job
            .contract
            .done_criteria
            .iter()
            .map(|criterion| sanitize(criterion))
            .collect(),
        phase: job.checkpoint.phase.clone(),
        progress_summary: sanitize(&job.checkpoint.progress_summary),
        blocker: sanitize(&job.checkpoint.blocker),
        recent_tool_names: job.checkpoint.recent_tool_names.clone(),
        changed_files: job
            .checkpoint
            .changed_file_summaries
            .iter()
            .map(|file| sanitize(file))
            .collect(),
        issue,
        output: sanitize_text(&job.result.output, workspace),
        error: sanitize_text(
            &if job.result.error.trim().is_empty() {
                job.snapshot.error.clone()
            } else {
                job.result.error.clone()
            },
            workspace,
        ),
        allowed: job.allowed.clone(),
    }
}

impl Reviewer for ProviderReviewer {
    fn review<'a>(&'a self, job: ReviewJob) -> BoxFuture<'a, ReviewOutcome> {
        Box::pin(async move { self.review_inner(job).await })
    }
}

impl ProviderReviewer {
    async fn review_inner(&self, job: ReviewJob) -> ReviewOutcome {
        let model_id = job.model_id.trim().to_owned();
        if model_id.is_empty() {
            return Err(bounded_error("supervisor model is required"));
        }
        let input = review_input(&job);
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let aggregate = job.identity.aggregate_id.trim();
        let request_id = format!("{aggregate}-supervisor-request-{sequence}");
        let conversation_id = format!("{aggregate}-supervisor-conversation-{sequence}");
        let model_call_id = format!(
            "{}-supervisor-model-{sequence}",
            job.identity.task_id.trim()
        );
        let allowed = job.allowed.clone();
        let messages = vec![
            Message {
                role: "system".into(),
                content: system_prompt(&allowed),
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: review_prompt(&input),
                ..Default::default()
            },
        ];
        let stable_message_count = messages.len() as i64;
        let request = StreamRequest {
            model_call_id: model_call_id.clone(),
            base_url: self.base_url.clone(),
            model_id: model_id.clone(),
            provider_model_id: String::new(),
            max_tokens: REVIEW_MAX_OUTPUT_TOKENS,
            anthropic_max_tokens: REVIEW_MAX_OUTPUT_TOKENS,
            thinking_effort: job.thinking_effort.trim().to_owned(),
            conversation_id,
            stable_message_count,
            messages,
            provider: self.provider.clone(),
            ..Default::default()
        };
        let mut text = String::new();
        let mut usage = Usage::default();
        let stream = self.client.stream(
            &request,
            &self.channel,
            Timeouts::for_idle(REVIEW_TIMEOUT),
            |event| match event {
                ModelEvent::TextDelta(delta) => text.push_str(&delta),
                ModelEvent::TurnFinished {
                    usage: reported, ..
                } => usage = reported,
                _ => {}
            },
        );
        let outcome = tokio::time::timeout(REVIEW_TIMEOUT, stream).await;
        let status = if outcome.is_ok() {
            "completed"
        } else {
            "provider_error"
        };
        if let Some(sink) = &self.usage_sink {
            sink(ReviewUsage {
                request_id,
                model_call_id,
                task_id: job.identity.task_id.clone(),
                role: "supervisor".into(),
                model: model_id,
                status: status.into(),
                error: String::new(),
                usage,
            });
        }
        let result = match outcome {
            Err(_) => Err("supervisor review timed out".to_owned()),
            Ok(Err(error)) => Err(error.to_string()),
            Ok(Ok(())) => Ok(()),
        };
        match result {
            Err(error) => Err(bounded_error(&error)),
            Ok(()) => {
                // Go additionally stamps the decision's round and step here;
                // they are display metadata nothing downstream reads, so the
                // decoded verdict is returned as is.
                let decision: Decision = decode(&text, &allowed)?;
                Ok(decision)
            }
        }
    }
}
