//! When the context has grown too large and what is done about it (Go
//! `compaction.go`), as far as it is arithmetic and ordering.

use crate::recovery::COMPACTION_AUTO_RESERVE_TOKENS;

/// The window assumed when the conversation does not know its model's.
pub const DEFAULT_CONTEXT_WINDOW: i64 = 64_000;
/// How much of the window a request may use before compacting.
pub const BUDGET_RATIO: f64 = 0.8;
/// How many turns a projection keeps verbatim at the end.
pub const RECENT_TAIL_TURNS: i64 = 5;
/// The code a turn ends with when even a forced compaction cannot make room.
pub const OVERFLOW_TERMINAL_CODE: &str = "context_overflow_after_compaction";

/// The window of the conversation's model.
pub fn window_size(token_details_max_tokens: u32) -> i64 {
    if token_details_max_tokens > 0 {
        i64::from(token_details_max_tokens)
    } else {
        DEFAULT_CONTEXT_WINDOW
    }
}

/// What the context is taken to hold, as a safe overestimate: the local
/// estimate, but never less than what the provider last counted, nor than
/// what was measured when automatic compaction was last asked for.
pub fn pressure_tokens(
    anchored_estimate: i64,
    provider_used: u32,
    compaction_pending: bool,
    pending_prompt_tokens: i64,
) -> i64 {
    let mut tokens = anchored_estimate.max(i64::from(provider_used));
    if compaction_pending {
        tokens = tokens.max(pending_prompt_tokens);
    }
    tokens
}

/// What is kept free for the answer: the budget the stream computed, else
/// what the conversation remembers, else the standard amount.
pub fn reserve_tokens(stream_reserve: i64, remembered_reserve: i64) -> i64 {
    [stream_reserve, remembered_reserve]
        .into_iter()
        .find(|reserve| *reserve > 0)
        .unwrap_or(COMPACTION_AUTO_RESERVE_TOKENS)
}

/// What the tokens a request may use come to.
pub fn budget_tokens(window: i64, reserve: i64) -> i64 {
    (window as f64 * BUDGET_RATIO) as i64 - reserve
}

/// What the budget is, if the context has outgrown it. A window of zero or
/// less means the model is unknown and nothing is compacted. A pending
/// request to compact adds nothing: it only counts while the context is
/// still over the same budget.
pub fn overflow(window: i64, context_tokens: i64, reserve: i64) -> Option<i64> {
    if window <= 0 {
        return None;
    }
    let budget = budget_tokens(window, reserve);
    (context_tokens > 0 && context_tokens > budget).then_some(budget)
}

/// How many recent turns a forced compaction keeps: fewer for each time it
/// had to be tried, but at least one.
pub fn forced_recent_tail_turns(overflow_attempts: i64) -> i64 {
    (RECENT_TAIL_TURNS - overflow_attempts - 1).max(1)
}

/// What a turn is told when no compaction can make the request fit.
pub fn overflow_message(estimated_tokens: i64, budget: i64) -> String {
    format!(
        "compiled prompt exceeds context budget before provider request (estimated={estimated_tokens} budget={budget})"
    )
}

/// What the compiled prompt (messages and tool descriptors) is estimated to
/// hold, with no measurement to lean on.
pub fn estimate_prompt_tokens(messages: &[crate::model::types::Message], tools: &[String]) -> i64 {
    crate::delegated_compaction::estimate_messages(messages)
        + tools
            .iter()
            .map(|tool| crate::delegated_compaction::estimate_text(tool))
            .sum::<i64>()
}

/// The last request's measured input, in tokens, and how many messages it held.
#[derive(Clone, Copy, Debug, Default)]
pub struct UsageAnchor {
    pub tokens: u32,
    pub message_count: i64,
}

/// Whether the anchor still stands for the start of these messages: it
/// does unless history was rewritten to be shorter than the anchor.
pub fn anchor_applies(anchor: UsageAnchor, message_count: usize) -> bool {
    anchor.tokens > 0 && anchor.message_count > 0 && anchor.message_count <= message_count as i64
}

/// The prompt's size with the measured part taken as measured: the anchor's
/// tokens, plus an estimate for the messages after it. Without a usable
/// anchor it is the plain estimate.
pub fn estimate_prompt_tokens_anchored(
    anchor: Option<UsageAnchor>,
    messages: &[crate::model::types::Message],
    tools: &[String],
) -> i64 {
    let Some(anchor) = anchor.filter(|anchor| anchor_applies(*anchor, messages.len())) else {
        return estimate_prompt_tokens(messages, tools);
    };
    let counted = anchor.message_count as usize;
    i64::from(anchor.tokens) + crate::delegated_compaction::estimate_messages(&messages[counted..])
}
