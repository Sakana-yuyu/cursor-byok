//! Assembling the conversation a run starts with (Go
//! `backend/forwarder/runtime_summary.go` `bootstrapRuntimeConversation`):
//! load or create, import a client-sent state into an empty one, resolve
//! the mode and the context budget, stamp the loop fields and build the
//! turn's entries.
//!
//! The world is behind the seams: the store is optional, the context
//! budget comes from a resolver closure (the channel lookup is the
//! service's), and the parent link looks its records up through the
//! registry the RunSSE headers feed.

use cursor_proto::agent::v1::AgentMode;

use crate::entries::{mode_alias, parse_mode_alias};
use crate::history::{ConversationFile, ConversationFileStore, HistoryEntry};
use crate::imported_blobs::DiskKvReader;
use crate::runtime_summary::{
    ChildParentLink, apply_conversation_context_budget, apply_resolved_child_parent_link,
    new_runtime_conversation,
};
use crate::service_intent::InboundIntent;

/// Go `projectedConversationMaxTokens` is the fallback budget.
use crate::compaction_summary::PROJECTED_CONVERSATION_MAX_TOKENS;

/// What the bootstrap produced: the conversation, the effective mode,
/// the turn sequence and the entries (imported first, then the turn's).
pub struct Bootstrapped {
    pub conversation: ConversationFile,
    pub effective_mode: AgentMode,
    pub turn_seq: i64,
    pub entries: Vec<HistoryEntry>,
}

/// The seams `bootstrapRuntimeConversation` reads the world through.
pub struct BootstrapSeams<'a> {
    /// The conversation store; `None` keeps everything in memory.
    pub store: Option<&'a ConversationFileStore>,
    /// Go `resolveModelContextBudget(...).EffectiveTokens`: the channel
    /// lookup is the service's, the clamping happens here.
    pub resolve_budget_tokens: &'a dyn Fn(&str, &str, i32) -> i64,
    /// The parent-link record a child run's headers left, by child
    /// request id (Go `childParentLinkFor`).
    pub parent_link_for: &'a dyn Fn(&str) -> Option<ChildParentLink>,
    /// Which conversation a request belongs to (Go
    /// `conversationIDForRequest`).
    pub conversation_for_request: &'a dyn Fn(&str) -> String,
    /// The client's disk KV for imported blobs.
    pub read_disk_kv: &'a DiskKvReader<'a>,
}

/// Go `clampInt64ToUint32` for the budget tokens.
fn clamp_i64_to_u32(value: i64) -> u32 {
    value.clamp(0, u32::MAX as i64) as u32
}

/// Go `bootstrapRuntimeConversation`.
pub fn bootstrap_runtime_conversation(
    intent: &InboundIntent,
    seams: &BootstrapSeams<'_>,
) -> Result<Bootstrapped, String> {
    let context_window_tokens = clamp_i64_to_u32((seams.resolve_budget_tokens)(
        &intent.model_id,
        &intent.model_name,
        intent.requested_context_window_tokens,
    ));
    let mut conversation = match seams.store {
        Some(store) => store
            .load(&intent.conversation_id)
            .map_err(|error| error.to_string())?,
        None => None,
    };
    let mut conversation = match conversation.take() {
        Some(conversation) => conversation,
        None => new_runtime_conversation(
            &intent.conversation_id,
            AgentMode::try_from(intent.mode).unwrap_or(AgentMode::Unspecified),
        )?,
    };
    let mut imported_entries: Vec<HistoryEntry> = Vec::new();
    if conversation.entries.is_empty()
        && let Some(state) = intent.conversation_state.as_ref()
    {
        imported_entries = crate::conversation_import::import_conversation_state(
            &mut conversation,
            Some(state),
            &intent.pre_fetched_blobs,
            seams.read_disk_kv,
        )?;
    }
    if conversation.conversation_id.trim().is_empty() {
        conversation.conversation_id = intent.conversation_id.trim().to_owned();
    }
    if conversation.root_conversation_id.trim().is_empty() {
        conversation.root_conversation_id = conversation.conversation_id.trim().to_owned();
    }
    let intent_mode = AgentMode::try_from(intent.mode).unwrap_or(AgentMode::Unspecified);
    if intent.has_explicit_mode {
        let alias = mode_alias(intent_mode)
            .ok_or_else(|| format!("unsupported mode alias: {intent_mode:?}"))?;
        conversation.mode = alias.to_owned();
    } else if conversation.mode.trim().is_empty() {
        let alias = mode_alias(intent_mode)
            .ok_or_else(|| format!("unsupported mode alias: {intent_mode:?}"))?;
        conversation.mode = alias.to_owned();
    }
    if !intent.subagent_type_name.trim().is_empty() {
        conversation.subagent_type_name = intent.subagent_type_name.trim().to_owned();
    }
    // The parent link comes from the RunSSE headers; the run request
    // itself carries nothing about the parent.
    if let Some(link) = (seams.parent_link_for)(&intent.request_id) {
        apply_resolved_child_parent_link(&mut conversation, &link, seams.conversation_for_request);
    }
    if intent.mcp_tools_provided {
        conversation.mcp_tools = intent
            .request_context
            .as_ref()
            .map(|context| context.tools.clone())
            .unwrap_or_default();
        conversation.mcp_tools_initialized = true;
    }
    if context_window_tokens > 0 {
        apply_conversation_context_budget(&mut conversation, context_window_tokens);
    } else if conversation.token_details_max_tokens == 0 {
        conversation.token_details_max_tokens = PROJECTED_CONVERSATION_MAX_TOKENS as u32;
    }
    let mut turn_seq = conversation.next_turn_seq;
    if turn_seq <= 0 {
        turn_seq = 1;
    }
    let effective_mode = parse_mode_alias(&conversation.mode)?;
    let entries = crate::run_entries::build_run_entries(
        &crate::run_entries::RunInput {
            request_id: &intent.request_id,
            user_message: intent.user_message.as_ref(),
            request_context: intent.request_context.as_ref(),
            mode: effective_mode,
            has_explicit_mode: intent.has_explicit_mode,
            mode_source: intent.mode_source.as_str(),
            model_id: &intent.model_id,
            model_name: &intent.model_name,
            prewarm: intent.prewarm,
        },
        turn_seq,
    )?;
    conversation.current_request_id = intent.request_id.trim().to_owned();
    conversation.current_turn_seq = turn_seq;
    conversation.current_loop_id = format!("{}:{}", turn_seq, intent.request_id.trim());
    conversation.current_loop_status = "running".to_owned();
    if conversation.next_turn_seq <= turn_seq {
        conversation.next_turn_seq = turn_seq + 1;
    }
    let mut all_entries = imported_entries;
    all_entries.extend(entries);
    Ok(Bootstrapped {
        conversation,
        effective_mode,
        turn_seq,
        entries: all_entries,
    })
}

/// Go's normalization of the agent-transcripts folder onto the
/// conversation (the piece of `handleRunIntent` right after bootstrap).
pub fn apply_agent_transcripts_folder(intent: &InboundIntent, conversation: &mut ConversationFile) {
    if let Some(request_context) = intent.request_context.as_ref()
        && let Some(env) = request_context.env.as_ref()
    {
        let folder =
            crate::rewind::normalize_agent_transcripts_folder(&env.agent_transcripts_folder);
        if !folder.is_empty() {
            conversation.agent_transcripts_folder = folder;
        }
    }
}
