//! The prompt's size shown to the client, split into where it went
//! (Go `estimateCheckpointPromptTokenBreakdown`).

use cursor_proto::agent::v1::{PromptTokenBreakdownCategory, PromptTokenBreakdownSnapshot};

use crate::delegated_compaction::{estimate_message, estimate_text};
use crate::model::types::Message;
use crate::token_usage::clamp_to_u32;

/// Whether a message carries a compaction summary.
pub fn is_conversation_summary_message(message: &Message) -> bool {
    message.content.contains("<conversation_summary>")
        || message.content.contains("</conversation_summary>")
}

/// Tokens in the system prompt, the compaction summaries, and everything else.
pub fn message_breakdown_tokens(messages: &[Message]) -> (i64, i64, i64) {
    let (mut system, mut summary, mut conversation) = (0, 0, 0);
    for message in messages {
        let tokens = estimate_message(message);
        if message.role.trim() == "system" {
            system += tokens;
        } else if is_conversation_summary_message(message) {
            summary += tokens;
        } else {
            conversation += tokens;
        }
    }
    (system, summary, conversation)
}

fn push_category(
    categories: &mut Vec<PromptTokenBreakdownCategory>,
    id: &str,
    label: &str,
    tokens: i64,
) {
    if tokens <= 0 {
        return;
    }
    categories.push(PromptTokenBreakdownCategory {
        id: id.into(),
        label: label.into(),
        estimated_tokens: clamp_to_u32(tokens),
        character_count: None,
    });
}

/// The breakdown for a checkpoint; none when the model's window is unknown.
/// `compiled` is the compiled prompt's messages and tool descriptors, when
/// there is one.
pub fn checkpoint_breakdown(
    compiled: Option<(&[Message], &[String])>,
    used_tokens: u32,
    max_tokens: u32,
) -> Option<PromptTokenBreakdownSnapshot> {
    if max_tokens == 0 {
        return None;
    }
    let mut categories = Vec::with_capacity(4);
    if let Some((messages, tools)) = compiled {
        let (system, summary, conversation) = message_breakdown_tokens(messages);
        let tool_tokens: i64 = tools.iter().map(|tool| estimate_text(tool)).sum();
        push_category(&mut categories, "system_prompt", "System Prompt", system);
        push_category(&mut categories, "tools", "Tools", tool_tokens);
        push_category(
            &mut categories,
            "summarized_conversation",
            "Summarized Conversation",
            summary,
        );
        push_category(
            &mut categories,
            "conversation",
            "Conversation",
            conversation,
        );
    } else if used_tokens > 0 {
        push_category(
            &mut categories,
            "conversation",
            "Conversation",
            i64::from(used_tokens),
        );
    }
    let category_total: i64 = categories
        .iter()
        .map(|category| i64::from(category.estimated_tokens))
        .sum();
    let total_used_tokens = if category_total > i64::from(used_tokens) {
        clamp_to_u32(category_total)
    } else {
        used_tokens
    };
    Some(PromptTokenBreakdownSnapshot {
        total_used_tokens,
        max_tokens,
        categories,
    })
}

/// A count clamped into the range of an `i32` (Go `clampInt64ToInt32`).
pub fn clamp_to_i32(value: i64) -> i32 {
    value.clamp(0, i64::from(i32::MAX)) as i32
}
