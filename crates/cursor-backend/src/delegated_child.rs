//! The conversation a delegated worker keeps: a copy of its parent's, under
//! ids of its own, with nothing of the parent's usage in it.

use crate::delegated_pass::Identity;
use crate::history::ConversationFile;

/// What the task request says about where the worker comes from.
#[derive(Clone, Debug, Default)]
pub struct Origin<'a> {
    pub conversation_id: &'a str,
    pub root_conversation_id: &'a str,
    pub parent_tool_call: &'a str,
    pub subagent_type: &'a str,
}

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or("")
        .to_string()
}

/// The worker's conversation. `parent` is the stored conversation of
/// `origin.conversation_id`, if there is one; `context_window` is what the
/// model's window is known to be (0 if not).
pub fn build_child_conversation(
    parent: Option<&ConversationFile>,
    origin: &Origin,
    identity: &Identity,
    context_window: u32,
) -> ConversationFile {
    let parent_id = origin.conversation_id.trim();
    let mut child = match parent {
        Some(parent) => parent.clone(),
        None => ConversationFile {
            next_turn_seq: 1,
            next_entry_seq: 1,
            ..ConversationFile::default()
        },
    };
    let own_root = child.root_conversation_id.clone();
    child.conversation_id = identity.conversation_id.clone();
    child.parent_conversation_id = parent_id.to_string();
    child.root_conversation_id = first_non_empty(&[
        origin.root_conversation_id,
        &own_root,
        parent_id,
        &identity.conversation_id,
    ]);
    child.parent_tool_call_id = origin.parent_tool_call.trim().to_string();
    child.subagent_type_name = first_non_empty(&[origin.subagent_type, "generalPurpose"]);
    child.current_request_id = identity.request_id.clone();
    child.latest_request_prefix = None;
    child.last_provider_call = None;
    // The worker has a prompt of its own: what the parent's usage says
    // about a whole conversation must not bound it.
    child.token_details_used_tokens = 0;
    child.usage_anchor_tokens = 0;
    child.usage_anchor_message_count = 0;
    child.token_details_max_tokens = context_window;
    child
}
