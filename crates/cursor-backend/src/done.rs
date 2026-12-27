//! What is done when a provider pass ends (Go `handleProviderDoneEvent`).
//!
//! The pass ended with an error, or well. Either way a few things are tried
//! one after the other, and the first that applies decides: this gives the
//! order and the conditions, as a list the caller goes through.

use crate::control::ProviderAction;
use crate::turn::{Disposition, PendingCompletion, Usage};

/// Whether the provider's reason for stopping is a refusal to be taken as it
/// is: going on would only be refused again.
pub fn is_policy_blocked(finish_reason: &str) -> bool {
    matches!(
        finish_reason.trim().to_lowercase().as_str(),
        "content_filter" | "refusal"
    )
}

/// Whether the reply was cut at the output limit.
pub fn is_max_output_tokens_truncation(finish_reason: &str) -> bool {
    matches!(
        finish_reason.trim(),
        "max_output_tokens" | "max_tokens" | "length" | "incomplete"
    )
}

/// Whether the provider said the request was larger than its window.
pub fn is_context_length_exceeded(message: &str) -> bool {
    let message = message.to_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "exceeds the context window",
        "exceeds context window",
        "prompt is too long",
        "model_context_window_exceeded",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// A 400 that a second try may get past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider400 {
    /// The provider says the content is there already.
    ContentExists,
    /// The provider refused the description of a tool it names.
    ToolSchema,
}

/// What is known when a pass ends with an error.
#[derive(Clone, Copy, Debug, Default)]
pub struct ErrorFacts<'a> {
    /// The pass was called off, or the stream is over: nothing to do.
    pub interrupted_or_over: bool,
    /// The request was refused before it was sent, for being unfit.
    pub budget_invalid: bool,
    /// A tool was asked for in this pass.
    pub had_tool: bool,
    pub context_length_exceeded: bool,
    pub max_tokens_exceeded: bool,
    pub provider400: Option<Provider400>,
    /// The error is one the provider ended the turn with.
    pub provider_terminal: bool,
    pub provider_pass: i32,
    pub text: &'a str,
    pub reasoning: &'a str,
    pub signature: &'a str,
    pub summary_len: usize,
}

/// One thing to try when a pass ends with an error. The caller goes through
/// the list; the first that recovers ends it, and the last always does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorAttempt {
    /// Nothing is to be done.
    Ignore,
    /// Fail the stream: the request was unfit (`context_budget_invalid`).
    FailBudgetInvalid,
    /// Narrow the request the budget rejected.
    NarrowBudget,
    /// Compact, and try again.
    CompactOverflow,
    /// Lower `max_tokens`, and try again.
    LowerMaxTokens,
    /// Try again, the 400 being one that goes away.
    Retry400(Provider400),
    /// Continue the stream that broke after output.
    RetryStream,
    /// End the turn with the provider's error. `end_turn`: the turn is ended
    /// by it, no tool having been asked for.
    CloseWithProviderError { end_turn: bool },
    /// Save what was shown, and fail the stream (`unknown`).
    FailUnknown,
}

/// What to try when a pass ends with an error, in order.
pub fn error_plan(facts: &ErrorFacts<'_>) -> Vec<ErrorAttempt> {
    if facts.interrupted_or_over {
        return vec![ErrorAttempt::Ignore];
    }
    if facts.budget_invalid {
        return vec![ErrorAttempt::FailBudgetInvalid];
    }
    let mut plan = Vec::new();
    // The tool count was cleared when the pass was closed, so the one that
    // was taken before keeps a tool from being run twice.
    if !facts.had_tool {
        plan.push(ErrorAttempt::NarrowBudget);
    }
    if facts.context_length_exceeded {
        plan.push(ErrorAttempt::CompactOverflow);
    }
    if facts.text.is_empty() && facts.max_tokens_exceeded {
        plan.push(ErrorAttempt::LowerMaxTokens);
    }
    if let Some(reason) = facts.provider400
        && facts.provider_pass == 1
        && facts.text.trim().is_empty()
        && facts.reasoning.trim().is_empty()
        && facts.signature.trim().is_empty()
        && facts.summary_len == 0
        && !facts.had_tool
    {
        plan.push(ErrorAttempt::Retry400(reason));
    }
    plan.push(ErrorAttempt::RetryStream);
    plan.push(if facts.provider_terminal {
        ErrorAttempt::CloseWithProviderError {
            end_turn: !facts.had_tool,
        }
    } else {
        ErrorAttempt::FailUnknown
    });
    plan
}

/// What is known when a pass ends well.
#[derive(Clone, Copy, Debug, Default)]
pub struct DoneFacts<'a> {
    /// Execs and questions waiting for the client.
    pub pending_bridges: usize,
    /// One of the questions is for the user to answer.
    pub awaiting_user: bool,
    pub finish_reason: &'a str,
    pub had_tool: bool,
    /// The completion an earlier pass left, as far as it was decided.
    pub existing_completion: Option<Disposition>,
    /// A tool that ends the turn was asked for.
    pub terminal_tool: bool,
    pub text: &'a str,
}

/// One thing to try when a pass ends well. As for the errors, the caller goes
/// through the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoneAttempt {
    /// Things are waiting for the client: remember how the turn goes on once
    /// they are answered, and wait.
    WaitForClient {
        awaiting_user: bool,
        disposition: Disposition,
    },
    /// A subagent stopped with nothing to say after a tool's result.
    SubagentEmptyStop,
    /// An earlier pass left a completion; carry it out.
    ExistingCompletion { disposition: Disposition },
    /// The pass asked for tools or said it would: call it again.
    ResumeAfterTools,
    /// The reply was cut with nothing to read: ask the model to answer.
    RecoverEmptyTruncation,
    /// The reply was cut after some text: continue it.
    ContinueOutput,
    /// The reply was cut, and cannot be continued: end the turn as failed.
    FailTruncated,
    /// The turn is over.
    Complete,
}

/// What to try when a pass ends well, in order.
pub fn done_plan(facts: &DoneFacts<'_>) -> Vec<DoneAttempt> {
    if facts.pending_bridges > 0 {
        return vec![DoneAttempt::WaitForClient {
            awaiting_user: facts.awaiting_user,
            disposition: Disposition::for_external_results(
                facts.finish_reason,
                facts.awaiting_user,
                facts.had_tool,
            ),
        }];
    }
    let mut plan = Vec::new();
    match facts.existing_completion {
        None => plan.push(DoneAttempt::SubagentEmptyStop),
        Some(disposition) => {
            return vec![DoneAttempt::ExistingCompletion { disposition }];
        }
    }
    // A pass the provider's policy ended is not gone on from, whatever tools
    // it seems to have asked for.
    let blocked = is_policy_blocked(facts.finish_reason);
    if (facts.had_tool || crate::turn::resumes_after_tool_results(facts.finish_reason))
        && !facts.terminal_tool
        && !blocked
    {
        plan.push(DoneAttempt::ResumeAfterTools);
        return plan;
    }
    let truncated = is_max_output_tokens_truncation(facts.finish_reason) && !facts.had_tool;
    let has_text = !facts.text.trim().is_empty();
    if truncated && !has_text {
        plan.push(DoneAttempt::RecoverEmptyTruncation);
    }
    if truncated && has_text {
        plan.push(DoneAttempt::ContinueOutput);
        plan.push(DoneAttempt::FailTruncated);
        return plan;
    }
    plan.push(DoneAttempt::Complete);
    plan
}

/// The completion an earlier pass left, with what this pass knows put in:
/// the model call and pass when it had none, and this pass's usage.
pub fn finish_existing_completion(
    existing: &PendingCompletion,
    model_call_id: &str,
    current_pass: i32,
    usage: Usage,
) -> PendingCompletion {
    let mut completion = existing.clone();
    if completion.model_call_id.trim().is_empty() {
        model_call_id.clone_into(&mut completion.model_call_id);
    }
    if completion.provider_pass == 0 {
        completion.provider_pass = current_pass;
    }
    completion.usage = usage;
    completion
}

/// What the turn asks of the provider after an existing completion: it is
/// resumed when the completion says so.
pub fn existing_completion_action(disposition: Disposition) -> ProviderAction {
    if disposition == Disposition::ResumeAfterExternal {
        ProviderAction::Resume
    } else {
        ProviderAction::None
    }
}
