//! Producing the [`TurnPlan`] of a run (the piece of Go `handleRunIntent`
//! between decoding the intent and touching the stream): normalise the
//! user message, enrich the request context with what the disk scan
//! found, bootstrap the conversation, decide whether the client rewound,
//! and put the replay of backgrounded delegations in front.
//!
//! The enrichment seam keeps the scan ordering inside the assembly —
//! production wires the real scanners behind it.

use cursor_proto::agent::v1::conversation_action::Action;

use crate::followup_cancel::pending_entries;
use crate::history::HistoryEntry;
use crate::prompt_guard::normalize_user_message_for_storage;
use crate::rewind::{self, Input as RewindInput};
use crate::run_entries::RunInput;
use crate::service_bootstrap::{BootstrapSeams, apply_agent_transcripts_folder};
use crate::service_intent::InboundIntent;
use crate::service_run::Persist;
use crate::service_run_effects::TurnPlan;

/// What the assembly asks of the world beyond the bootstrap seams.
pub struct PrepareSeams<'a> {
    pub bootstrap: BootstrapSeams<'a>,
    /// Go `enrichRequestContextWithScannedAssets`: the scan itself is
    /// disk work, but it happens here in the order.
    pub enrich_request_context: &'a dyn Fn(&mut InboundIntent),
}

/// Go `conversationActionCase(...) == "user_message_action"`.
fn is_user_message_action(intent: &InboundIntent) -> bool {
    let action = intent
        .client_message
        .as_ref()
        .and_then(crate::intent_extract::inbound_conversation_action);
    matches!(
        action.and_then(|action| action.action.as_ref()),
        Some(Action::UserMessageAction(_))
    )
}

/// The entries before the target turn (Go `prefixEntriesBeforeTurn`).
fn prefix_entries_before_turn(entries: &[HistoryEntry], target_turn_seq: i64) -> Vec<HistoryEntry> {
    entries
        .iter()
        .filter(|entry| entry.turn_seq < target_turn_seq)
        .cloned()
        .collect()
}

/// The text the stream remembers as the user's latest (Go
/// `userMessageText`).
pub fn user_message_text(user_message: Option<&cursor_proto::agent::v1::UserMessage>) -> String {
    user_message
        .map(|message| message.text.trim().to_owned())
        .unwrap_or_default()
}

/// Go `handleRunIntent`'s preparation half: everything up to the point
/// where the stream is opened. The persist decision follows the store's
/// presence, as in Go.
pub fn prepare_turn_plan(
    intent: &mut InboundIntent,
    seams: &PrepareSeams<'_>,
    reuse_active: bool,
) -> Result<TurnPlan, String> {
    if let Some(user_message) = intent.user_message.as_ref() {
        intent.user_message = Some(normalize_user_message_for_storage(user_message));
    }
    (seams.enrich_request_context)(intent);
    let bootstrapped =
        crate::service_bootstrap::bootstrap_runtime_conversation(intent, &seams.bootstrap)?;
    let mut conversation = bootstrapped.conversation;
    apply_agent_transcripts_folder(intent, &mut conversation);
    let mut turn_seq = bootstrapped.turn_seq;
    let effective_mode = bootstrapped.effective_mode;
    let mut entries = bootstrapped.entries;
    let rewind_input = RewindInput {
        kind: intent.kind.clone(),
        prewarm: intent.prewarm,
        has_user_message: intent.user_message.is_some(),
        message_id: intent
            .user_message
            .as_ref()
            .map(|message| message.message_id.trim().to_owned())
            .unwrap_or_default(),
        user_message_action: is_user_message_action(intent),
        client_turn_count: intent
            .conversation_state
            .as_ref()
            .map(|state| state.turns.len()),
    };
    let next_turn_seq = conversation.next_turn_seq;
    let decision = rewind::decide(&rewind_input, Some((&conversation.entries, next_turn_seq)));
    let mut rewind_prefix: Vec<HistoryEntry> = Vec::new();
    if decision.apply {
        turn_seq = decision.target_turn_seq;
        entries = crate::run_entries::build_run_entries(
            &RunInput {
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
        rewind_prefix = prefix_entries_before_turn(&conversation.entries, decision.target_turn_seq);
    }
    // Delegations that finished in the background after their turn was
    // superseded replay in front of the new turn, never mid-turn.
    let replay = pending_entries(&conversation.entries, &intent.request_id, turn_seq);
    if !replay.is_empty() {
        let mut combined = replay;
        combined.extend(entries);
        entries = combined;
    }
    let persist = match (seams.bootstrap.store.is_some(), decision.apply) {
        (true, true) => Persist::Rewind,
        (true, false) => Persist::Save,
        (false, _) => Persist::Memory,
    };
    let normalized_folder = intent
        .request_context
        .as_ref()
        .and_then(|context| context.env.as_ref())
        .map(|env| crate::rewind::normalize_agent_transcripts_folder(&env.agent_transcripts_folder))
        .unwrap_or_default();
    Ok(TurnPlan {
        request_id: intent.request_id.clone(),
        conversation_id: intent.conversation_id.clone(),
        turn_seq,
        model_id: intent.model_id.clone(),
        model_name: intent.model_name.clone(),
        mode: effective_mode,
        latest_user_text: user_message_text(intent.user_message.as_ref()),
        prewarm: intent.prewarm,
        reuse_active,
        persist,
        conversation: Some(conversation),
        entries,
        rewind_prefix,
        normalized_transcripts_folder: normalized_folder,
        client_turn_count: rewind_input.client_turn_count,
    })
}
