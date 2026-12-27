//! The summary a turn leaves behind (Go `runtime_summary.go`): its one-line
//! text, how it ended, and the annotation that closes it. The pure parts
//! only.

use serde_json::{Map, Value};
use time::format_description::well_known::Rfc3339;

use crate::go_decode::members;
use crate::history::{ConversationFile, HistoryEntry, Timestamp};
use crate::shell_circuit::lower;

/// `text` cut to `max` characters, with an ellipsis where it was cut.
pub fn truncate_runes(text: &str, max: usize) -> String {
    if max == 0 || text.is_empty() {
        return String::new();
    }
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some((end, _)) => format!("{}…", &text[..end]),
    }
}

fn payload_text(entry: &HistoryEntry) -> Option<&str> {
    entry.payload.as_deref().map(|raw| raw.get())
}

/// The `text` of an assistant-text payload, read the way Go reads the
/// struct: a wrong type in any of its fields means nothing was read.
fn assistant_text(entry: &HistoryEntry) -> Option<String> {
    let raw = payload_text(entry)?;
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::Null => return Some(String::new()),
        Value::Object(_) => {}
        _ => return None,
    }
    let mut text = String::new();
    let mut failed = false;
    for (name, value) in members(raw) {
        let name = lower(&name);
        let value: Value = serde_json::from_str(value.get()).ok()?;
        match name.as_str() {
            "text" => match value {
                Value::String(item) => text = item,
                Value::Null => {}
                _ => failed = true,
            },
            "reasoning_content"
            | "reasoning_signature"
            | "reasoning_signature_source"
            | "reasoning_item_id"
            | "reasoning_status"
                if !matches!(value, Value::String(_) | Value::Null) =>
            {
                failed = true;
            }
            _ => {}
        }
    }
    (!failed).then_some(text)
}

/// The `type` and `value` of a metadata payload, read the way Go reads the
/// struct. `None` where it could not be read.
pub(crate) fn metadata(entry: &HistoryEntry) -> Option<(String, Map<String, Value>)> {
    let raw = payload_text(entry)?;
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::Null => return Some((String::new(), Map::new())),
        Value::Object(_) => {}
        _ => return None,
    }
    let mut kind = String::new();
    let mut value: Option<Map<String, Value>> = None;
    let mut failed = false;
    for (name, item) in members(raw) {
        let item: Value = serde_json::from_str(item.get()).ok()?;
        match lower(&name).as_str() {
            "type" => match item {
                Value::String(text) => kind = text,
                Value::Null => {}
                _ => failed = true,
            },
            "value" => match item {
                Value::Object(map) => value.get_or_insert_with(Map::new).extend(map),
                Value::Null => value = None,
                _ => failed = true,
            },
            _ => {}
        }
    }
    (!failed).then(|| (kind, value.unwrap_or_default()))
}

/// The one line that stands for a turn: what was asked, then what was said.
pub fn build_turn_summary_text(
    user_text: &str,
    accumulated_text: &str,
    conversation: Option<&ConversationFile>,
) -> String {
    let Some(conversation) = conversation else {
        return String::new();
    };
    let mut assistant = accumulated_text.trim().to_owned();
    if assistant.is_empty()
        && let Some(entry) = conversation
            .entries
            .iter()
            .rev()
            .find(|entry| entry.kind.trim() == "assistant_text")
        && let Some(text) = assistant_text(entry)
    {
        assistant = text.trim().to_owned();
    }
    let user = truncate_runes(user_text.trim(), 96);
    let assistant = truncate_runes(&assistant, 128);
    if user.is_empty() {
        assistant
    } else if assistant.is_empty() {
        user
    } else {
        format!("{user}：{assistant}")
    }
}

/// The entries of the given kinds.
pub fn filter_entries_by_kind<'a>(
    entries: &'a [HistoryEntry],
    kinds: &[&str],
) -> Vec<&'a HistoryEntry> {
    let allowed: Vec<&str> = kinds
        .iter()
        .map(|kind| kind.trim())
        .filter(|kind| !kind.is_empty())
        .collect();
    if entries.is_empty() || kinds.is_empty() {
        return Vec::new();
    }
    entries
        .iter()
        .filter(|entry| allowed.contains(&entry.kind.trim()))
        .collect()
}

fn time_text(at: &Timestamp) -> String {
    at.0.to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// What the live stream adds to an outcome.
pub struct StreamInfo<'a> {
    pub model_id: &'a str,
    pub turn_seq: i64,
    pub created_at: Timestamp,
}

fn text_of(map: &Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    }
}

/// How a request stands: still running, or how it ended.
pub fn build_summary_turn_outcome(
    stream: Option<&StreamInfo>,
    conversation: &ConversationFile,
    request_id: &str,
    model_call_id: &str,
) -> Map<String, Value> {
    let request = request_id.trim();
    let mut outcome = Map::new();
    outcome.insert("status".into(), "in_progress".into());
    outcome.insert("request_id".into(), request.into());
    outcome.insert("run_id".into(), request.into());
    outcome.insert("model_call_id".into(), model_call_id.trim().into());
    if let Some(stream) = stream {
        outcome.insert("model_id".into(), stream.model_id.trim().into());
        outcome.insert("is_prewarm".into(), false.into());
        outcome.insert("turn_seq".into(), stream.turn_seq.into());
        if !stream.created_at.is_zero() {
            outcome.insert("started_at".into(), time_text(&stream.created_at).into());
        }
    }
    if !conversation.updated_at.is_zero() {
        outcome.insert(
            "last_event_at".into(),
            time_text(&conversation.updated_at).into(),
        );
    }
    for entry in conversation.entries.iter().rev() {
        if entry.request_id.trim() != request || entry.kind.trim() != "metadata" {
            continue;
        }
        let Some((kind, value)) = metadata(entry) else {
            continue;
        };
        match kind.trim() {
            "turn_completed" => {
                outcome.insert("status".into(), "completed".into());
            }
            "provider_error" | "failed" => {
                let status = if kind.trim() == "failed" {
                    "failed"
                } else {
                    "provider_error"
                };
                outcome.insert("status".into(), status.into());
                let error = text_of(&value, "error");
                if !error.is_empty() {
                    outcome.insert("error".into(), error.into());
                }
            }
            _ => continue,
        }
        let call = text_of(&value, "model_call_id");
        if !call.is_empty() {
            outcome.insert("model_call_id".into(), call.into());
        }
        if !entry.created_at.is_zero() {
            outcome.insert("last_event_at".into(), time_text(&entry.created_at).into());
        }
        break;
    }
    outcome
}

/// The thought that closed the summary of a request, if one was recorded.
pub fn build_summary_annotations(
    conversation: Option<&ConversationFile>,
    request_id: &str,
) -> Option<Map<String, Value>> {
    let conversation = conversation?;
    for entry in conversation.entries.iter().rev() {
        if entry.request_id.trim() != request_id.trim() || entry.kind.trim() != "metadata" {
            continue;
        }
        let Some((kind, value)) = metadata(entry) else {
            continue;
        };
        if kind.trim() != "thought_annotation" || text_of(&value, "kind") != "summary_completed" {
            continue;
        }
        let thought = text_of(&value, "thought");
        if thought.is_empty() {
            continue;
        }
        let mut result = Map::new();
        result.insert("summary_completed_thought".into(), thought.into());
        return Some(result);
    }
    None
}

/// A conversation that begins with a run: numbered from turn one, rooted
/// at itself (Go `newRuntimeConversation`).
pub fn new_runtime_conversation(
    conversation_id: &str,
    mode: cursor_proto::agent::v1::AgentMode,
) -> Result<ConversationFile, String> {
    let normalized_id = conversation_id.trim();
    let alias =
        crate::entries::mode_alias(mode).ok_or_else(|| format!("mode {mode:?} has no alias"))?;
    let now = Timestamp::now();
    Ok(ConversationFile {
        conversation_id: normalized_id.to_owned(),
        root_conversation_id: normalized_id.to_owned(),
        mode: alias.to_owned(),
        created_at: now,
        updated_at: now,
        next_turn_seq: 1,
        next_entry_seq: 1,
        entries: Vec::with_capacity(16),
        ..ConversationFile::default()
    })
}

/// A changed budget invalidates what was measured against the old one:
/// the usage view, the anchor and any pending pressure marker all describe
/// a particular provider view (Go `applyConversationContextBudget`).
pub fn apply_conversation_context_budget(conversation: &mut ConversationFile, tokens: u32) {
    if tokens == 0 || conversation.token_details_max_tokens == tokens {
        return;
    }
    conversation.token_details_max_tokens = tokens;
    conversation.token_details_usage_view = String::new();
    crate::token_usage::clear_usage_anchor(conversation);
    crate::token_usage::clear_auto_compaction_state(conversation);
}

/// The parent link a child conversation carries, resolved by the service
/// from what the parent streams know (Go `childParentLink`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildParentLink {
    pub parent_tool_call_id: String,
    pub parent_request_id: String,
    pub root_parent_request_id: String,
}

/// Fills the empty parent fields of a child's metadata — never overwrites
/// what is already correct (Go `applyResolvedChildParentLink`). The
/// resolver answers which conversation a request belongs to. Returns
/// whether anything changed.
pub fn apply_resolved_child_parent_link(
    conversation: &mut ConversationFile,
    link: &ChildParentLink,
    resolve_conversation_for_request: &dyn Fn(&str) -> String,
) -> bool {
    let mut changed = false;
    if conversation.parent_tool_call_id.trim().is_empty()
        && !link.parent_tool_call_id.trim().is_empty()
    {
        conversation.parent_tool_call_id = link.parent_tool_call_id.trim().to_owned();
        changed = true;
    }
    let mut parent_conversation_id = String::new();
    if conversation.parent_conversation_id.trim().is_empty() {
        parent_conversation_id = resolve_conversation_for_request(&link.parent_request_id);
        if !parent_conversation_id.is_empty()
            && parent_conversation_id != conversation.conversation_id.trim()
        {
            conversation.parent_conversation_id = parent_conversation_id.clone();
            changed = true;
        }
    }
    // The root defaults to the conversation itself; a child must point at
    // the root turn or the paths that aggregate by root treat it as a
    // top-level conversation of its own.
    let mut root_conversation_id = resolve_conversation_for_request(&link.root_parent_request_id);
    if root_conversation_id.is_empty() {
        root_conversation_id = if conversation.parent_conversation_id.trim().is_empty() {
            parent_conversation_id
        } else {
            conversation.parent_conversation_id.trim().to_owned()
        };
    }
    if !root_conversation_id.is_empty()
        && root_conversation_id != conversation.conversation_id.trim()
    {
        let current = conversation.root_conversation_id.trim();
        if current.is_empty() || current == conversation.conversation_id.trim() {
            conversation.root_conversation_id = root_conversation_id;
            changed = true;
        }
    }
    changed
}
