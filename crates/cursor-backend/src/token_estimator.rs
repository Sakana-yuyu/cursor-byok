//! Port of `token_estimator.go` pieces nothing else covers: the
//! conservative context-pressure composition compaction decides on, the
//! local carry-forward check and the context-item estimate. The per-message
//! heuristics live in `delegated_compaction`/`compaction`, the checkpoint
//! breakdown in `token_breakdown`.

use crate::history::ConversationFile;
use crate::model::types::Message;
use crate::token_usage::max_positive;

/// `resolveContextPressureTokens`: the conservative token count automatic
/// compaction decides on. The compile estimate can undercount large
/// histories (tokenizer mismatch, omitted cache fields, sidecar
/// projection), so the persisted usage and the auto-compaction marker
/// still get their say — the largest positive figure wins. When a valid
/// usage anchor exists the anchored estimate replaces the raw heuristic.
pub fn resolve_context_pressure_tokens(
    conversation: Option<&ConversationFile>,
    messages: &[Message],
    tools: &[String],
) -> i64 {
    let anchor = conversation.map(|conversation| crate::compaction::UsageAnchor {
        tokens: conversation.usage_anchor_tokens,
        message_count: conversation.usage_anchor_message_count,
    });
    let mut tokens = crate::compaction::estimate_prompt_tokens_anchored(anchor, messages, tools);
    let Some(conversation) = conversation else {
        return tokens;
    };
    tokens = max_positive(&[tokens, i64::from(conversation.token_details_used_tokens)]);
    if conversation.auto_compaction_pending {
        tokens = max_positive(&[tokens, conversation.auto_compaction_prompt_tokens]);
    }
    tokens
}

/// `conversationHasLocalCarryForwardState`: a conversation that already
/// carries a summary needs no store lookup for its baseline.
pub fn has_local_carry_forward_state(conversation: Option<&ConversationFile>) -> bool {
    conversation
        .map(|conversation| !crate::compaction_entries::summary_texts(conversation).is_empty())
        .unwrap_or(false)
}

/// `estimateContextItemTokens`: the item marshalled as protojson, estimated
/// as text. Go falls back to the protobuf's `String()` when marshalling
/// fails; prost types cannot fail to marshal, so the fallback is dead in
/// practice.
pub fn estimate_context_item_tokens(item: &cursor_proto::aiserver::v1::ContextItem) -> i64 {
    match cursor_proto::to_json(item) {
        Ok(body) => crate::delegated_compaction::estimate_text(&body.to_string()),
        Err(_) => crate::delegated_compaction::estimate_text(&format!("{item:?}")),
    }
}
