//! Deciding whether a run starts over from an earlier message (Go
//! `rewind.go`): the client re-sends a message the server already holds, so
//! the history after it is dropped. The decision only; applying it to a
//! conversation is not here.

use std::collections::HashSet;

use serde_json::Value;

use crate::history::HistoryEntry;

/// What the decision takes from the inbound run.
#[derive(Clone, Debug, Default)]
pub struct Input {
    pub kind: String,
    pub prewarm: bool,
    /// Whether the intent carries a user message at all.
    pub has_user_message: bool,
    pub message_id: String,
    /// Whether the client message's action is a user-message action.
    pub user_message_action: bool,
    /// How many turns the client says it has; `None` where it sent no state.
    pub client_turn_count: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub evaluated: bool,
    pub apply: bool,
    pub reason: String,
    pub skip_reason: String,
    pub incoming_message_id: String,
    pub has_client_turn_count: bool,
    pub client_turn_count: usize,
    pub server_tail_turn_seq: i64,
    pub server_next_turn_seq: i64,
    pub target_turn_seq: i64,
    pub target_entry_seq: i64,
    pub target_request_id: String,
    pub match_count: usize,
    pub dropped_entry_count: usize,
    pub dropped_turn_count: usize,
    pub dropped_seq_start: i64,
    pub dropped_seq_end: i64,
    /// The `seq` of each entry that stays.
    pub prefix_seqs: Vec<i64>,
}

pub fn should_evaluate(input: &Input) -> bool {
    input.kind.trim() == "run"
        && !input.prewarm
        && input.has_user_message
        && input.user_message_action
}

/// The names a user message may carry in JSON, as `protojson` accepts them.
const USER_MESSAGE_FIELDS: [&str; 29] = [
    "text",
    "message_id",
    "selected_context",
    "mode",
    "is_simulated_msg",
    "best_of_n_group_id",
    "try_use_best_of_n_promotion",
    "rich_text",
    "simulated_msg_reason",
    "conversation_state_blob_id",
    "subagent_system_reminder",
    "triggering_user_info",
    "execute_plan_info",
    "simulated_message_metadata",
    "prompt_reference_id",
    "thread_id",
    "text_blob_id",
    "rich_text_blob_id",
    "hook_additional_contexts",
    "custom_mode_intent",
    "project_details",
    "turn_steer",
    "started_at_ms",
    "completed_at_ms",
    "sent_by_agent_id",
    "sent_by_voice_call",
    "sender",
    "forked_context",
    "reply_to",
];

fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The message ID of a stored user message, where the payload reads as one
/// under the full protobuf JSON mapping — Go's `protojson.Unmarshal`:
/// unknown fields, duplicate names and wrongly typed values all spoil the
/// read, snake_case and camelCase names both spell a field.
fn stored_message_id(entry: &HistoryEntry) -> Option<String> {
    let raw = entry.payload.as_deref()?.get();
    // Go protojson rejects a field spelled twice — once snake, once camel —
    // which neither the strict key scan nor prost-reflect catches: the two
    // keys differ as JSON object names. Every key is normalized to its
    // field's snake name here, and a repeat spoils the read the same way.
    let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let mut seen = HashSet::new();
    for key in map.keys() {
        let canonical = USER_MESSAGE_FIELDS
            .iter()
            .copied()
            .find(|name| *name == key || camel(name) == *key);
        match canonical {
            // Unknown keys are left for the protojson decode to reject.
            None => continue,
            Some(name) if !seen.insert(name) => return None,
            _ => {}
        }
    }
    let message: cursor_proto::agent::v1::UserMessage =
        crate::history::transcript::decode_proto_strict(raw).ok()?;
    Some(message.message_id)
}

/// The user-message entries that carry `message_id`, as indexes.
pub fn find_user_message_entries(entries: &[HistoryEntry], message_id: &str) -> Vec<usize> {
    let wanted = message_id.trim();
    if wanted.is_empty() || entries.is_empty() {
        return Vec::new();
    }
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.kind.trim() == "user_message")
        .filter(|(_, entry)| stored_message_id(entry).is_some_and(|id| id.trim() == wanted))
        .map(|(index, _)| index)
        .collect()
}

/// Whether `left` comes before `right`: by turn, then entry number, then
/// time.
pub fn earlier_entry(left: &HistoryEntry, right: &HistoryEntry) -> bool {
    if left.turn_seq != right.turn_seq {
        return left.turn_seq < right.turn_seq;
    }
    if left.seq != right.seq {
        return left.seq < right.seq;
    }
    left.created_at.0 < right.created_at.0
}

/// Which of the matches to start over from, and why.
pub fn select_match<'a>(
    matches: &[&'a HistoryEntry],
    client_turn_count: usize,
    has_client_turn_count: bool,
) -> (Option<&'a HistoryEntry>, &'static str) {
    if matches.is_empty() {
        return (None, "no_match");
    }
    if has_client_turn_count {
        let aligned = client_turn_count as i64 + 1;
        if let Some(found) = matches.iter().find(|entry| entry.turn_seq == aligned) {
            return (Some(found), "client_turn_count_aligned");
        }
        let mut candidate: Option<&HistoryEntry> = None;
        for entry in matches {
            if entry.turn_seq <= client_turn_count as i64 {
                continue;
            }
            if candidate.is_none_or(|best| earlier_entry(entry, best)) {
                candidate = Some(entry);
            }
        }
        if let Some(found) = candidate {
            return (Some(found), "first_match_after_client_turn_count");
        }
    }
    let mut selected = matches[0];
    for entry in &matches[1..] {
        if earlier_entry(entry, selected) {
            selected = entry;
        }
    }
    (Some(selected), "earliest_message_id_match")
}

pub fn max_turn_seq(entries: &[HistoryEntry]) -> i64 {
    entries.iter().map(|entry| entry.turn_seq).fold(0, i64::max)
}

/// How much the history loses from `target_turn_seq` on: entries, turns,
/// and the first and last entry number.
pub fn dropped_entry_stats(
    entries: &[HistoryEntry],
    target_turn_seq: i64,
) -> (usize, usize, i64, i64) {
    let mut turns = HashSet::new();
    let (mut count, mut start, mut end) = (0, 0i64, 0i64);
    for entry in entries {
        if entry.turn_seq < target_turn_seq {
            continue;
        }
        count += 1;
        if entry.turn_seq > 0 {
            turns.insert(entry.turn_seq);
        }
        if entry.seq > 0 && (start == 0 || entry.seq < start) {
            start = entry.seq;
        }
        if entry.seq > end {
            end = entry.seq;
        }
    }
    (count, turns.len(), start, end)
}

/// Whether to start over, and from where. `entries` and `next_turn_seq`
/// are the server's conversation, `None` if it has none.
pub fn decide(input: &Input, conversation: Option<(&[HistoryEntry], i64)>) -> Decision {
    let mut decision = Decision::default();
    if !should_evaluate(input) {
        return decision;
    }
    decision.evaluated = true;
    decision.incoming_message_id = input.message_id.trim().to_owned();
    decision.has_client_turn_count = input.client_turn_count.is_some();
    decision.client_turn_count = input.client_turn_count.unwrap_or(0);
    if let Some((entries, next)) = conversation {
        decision.server_tail_turn_seq = max_turn_seq(entries);
        decision.server_next_turn_seq = next;
    }
    if decision.incoming_message_id.is_empty() {
        decision.skip_reason = "missing_message_id".into();
        return decision;
    }
    let entries = match conversation {
        Some((entries, _)) if !entries.is_empty() => entries,
        _ => {
            decision.skip_reason = "message_id_not_found".into();
            return decision;
        }
    };
    let indexes = find_user_message_entries(entries, &decision.incoming_message_id);
    decision.match_count = indexes.len();
    if indexes.is_empty() {
        decision.skip_reason = "message_id_not_found".into();
        return decision;
    }
    let matches: Vec<&HistoryEntry> = indexes.iter().map(|&index| &entries[index]).collect();
    let (selected, reason) = select_match(
        &matches,
        decision.client_turn_count,
        decision.has_client_turn_count,
    );
    let selected = selected.expect("there is a match");
    decision.target_turn_seq = selected.turn_seq;
    decision.target_entry_seq = selected.seq;
    decision.target_request_id = selected.request_id.trim().to_owned();
    if decision.target_turn_seq <= 0 {
        decision.skip_reason = "target_turn_seq_missing".into();
        return decision;
    }
    let tail_beyond = decision.server_tail_turn_seq > decision.target_turn_seq;
    let client_behind = decision.has_client_turn_count
        && (decision.client_turn_count as i64) < decision.server_tail_turn_seq;
    if !tail_beyond && !client_behind {
        decision.skip_reason = "message_id_at_active_tail".into();
        return decision;
    }
    decision.apply = true;
    decision.reason = reason.into();
    decision.prefix_seqs = entries
        .iter()
        .filter(|entry| entry.turn_seq < decision.target_turn_seq)
        .map(|entry| entry.seq)
        .collect();
    (
        decision.dropped_entry_count,
        decision.dropped_turn_count,
        decision.dropped_seq_start,
        decision.dropped_seq_end,
    ) = dropped_entry_stats(entries, decision.target_turn_seq);
    decision
}

/// The imported turn IDs that stay after starting over.
pub fn imported_turn_prefix(
    imported: &[Vec<u8>],
    target_turn_seq: i64,
    client_turn_count: Option<usize>,
) -> Vec<Vec<u8>> {
    let mut keep = target_turn_seq - 1;
    if let Some(count) = client_turn_count {
        keep = count as i64;
    }
    if keep <= 0 || imported.is_empty() {
        return Vec::new();
    }
    let keep = keep.min(imported.len() as i64) as usize;
    imported[..keep].to_vec()
}

/// The largest context the projected conversation is measured against.
pub const PROJECTED_CONVERSATION_MAX_TOKENS: u32 = 64000;

/// Go `applyRunRewindConversationState`: what the new turn starts from after a
/// rewind. Usage anchors and auto-compaction state belonged to a history that
/// is gone.
pub fn apply_conversation_state(
    conversation: &mut crate::history::ConversationFile,
    request_id: &str,
    turn_seq: i64,
) {
    let request_id = request_id.trim();
    conversation.token_details_used_tokens = 0;
    conversation.usage_anchor_tokens = 0;
    conversation.usage_anchor_message_count = 0;
    if conversation.token_details_max_tokens == 0 {
        conversation.token_details_max_tokens = PROJECTED_CONVERSATION_MAX_TOKENS;
    }
    conversation.auto_compaction_pending = false;
    conversation.auto_compaction_prompt_tokens = 0;
    conversation.auto_compaction_reserve_tokens = 0;
    conversation.auto_compaction_triggered_at.clear();
    conversation.auto_compaction_source_model_call_id.clear();
    conversation.latest_request_prefix = None;
    conversation.last_provider_call = None;
    conversation.current_loop_id = format!("{turn_seq}:{request_id}");
    conversation.current_loop_status = "running".into();
    conversation.current_request_id = request_id.to_owned();
    conversation.current_turn_seq = turn_seq;
}

/// Go `applyRunRewindToConversation`: the history is cut back to the entries
/// before the target turn, the replacement run's entries go after them, and
/// the loop state is derived fresh. Entry sequence numbers restart from 1 —
/// the kept prefix entries carry their own, pushing the counter past them as
/// they are appended (Go `appendEntriesInPlace`).
pub fn apply_to_conversation(
    conversation: &mut crate::history::ConversationFile,
    decision: &Decision,
    entries: Vec<HistoryEntry>,
    request_id: &str,
    turn_seq: i64,
) {
    if !decision.apply {
        return;
    }
    // Go carries the prefix inside the decision; it is the entries before
    // the target turn of the very history the conversation still holds, so
    // cutting it out before the reset is the same entries.
    let prefix: Vec<HistoryEntry> = conversation
        .entries
        .iter()
        .filter(|entry| entry.turn_seq < decision.target_turn_seq)
        .cloned()
        .collect();
    conversation.entries.clear();
    conversation.next_entry_seq = 1;
    conversation.next_turn_seq = 1;
    let imported = std::mem::take(&mut conversation.imported_turn_ids);
    conversation.imported_turn_ids = imported_turn_prefix(
        &imported,
        decision.target_turn_seq,
        decision
            .has_client_turn_count
            .then_some(decision.client_turn_count),
    );
    // Go `appendReplacementRunEntries`: the kept prefix first, the
    // replacement run's entries after it.
    let mut replacement = prefix;
    replacement.extend(entries);
    conversation.append(replacement);
    apply_conversation_state(conversation, request_id, turn_seq);
    conversation.derive_loop_state();
}

/// Go `applyRunRewindMetadata`: the rewound conversation takes the identity
/// and settings of the one it replaces. `normalized_transcripts_folder` is the
/// source's folder after Go's `normalizeAgentTranscriptsFolder` (empty when it
/// is not an absolute `agent-transcripts` path).
pub fn apply_metadata(
    conversation: &mut crate::history::ConversationFile,
    source: Option<&crate::history::ConversationFile>,
    normalized_transcripts_folder: &str,
    request_id: &str,
    turn_seq: i64,
    client_turn_count: Option<usize>,
) {
    if let Some(source) = source {
        if !source.conversation_id.trim().is_empty() {
            conversation.conversation_id = source.conversation_id.trim().to_owned();
        }
        if !source.root_conversation_id.trim().is_empty() {
            conversation.root_conversation_id = source.root_conversation_id.trim().to_owned();
        }
        conversation.parent_conversation_id = source.parent_conversation_id.trim().to_owned();
        conversation.parent_tool_call_id = source.parent_tool_call_id.trim().to_owned();
        conversation.subagent_type_name = source.subagent_type_name.trim().to_owned();
        if !normalized_transcripts_folder.is_empty() {
            conversation.agent_transcripts_folder = normalized_transcripts_folder.to_owned();
        }
        if !source.mode.trim().is_empty() {
            conversation.mode = source.mode.trim().to_owned();
        }
        if source.token_details_max_tokens > 0 {
            conversation.token_details_max_tokens = source.token_details_max_tokens;
        }
        conversation.imported_turn_ids =
            imported_turn_prefix(&source.imported_turn_ids, turn_seq, client_turn_count);
    }
    apply_conversation_state(conversation, request_id, turn_seq);
}

/// Go `normalizeAgentTranscriptsFolder`: an absolute path whose last element
/// is `agent-transcripts`, cleaned; anything else is empty.
pub fn normalize_agent_transcripts_folder(path: &str) -> String {
    use crate::go_path::{base, clean, is_abs};
    let trimmed = path.trim();
    if trimmed.is_empty() || !is_abs(trimmed) {
        return String::new();
    }
    let cleaned = clean(trimmed);
    if base(&cleaned) != "agent-transcripts" {
        return String::new();
    }
    cleaned
}
