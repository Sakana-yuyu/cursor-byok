//! The history mark for a turn a dead process left running
//! (Go `interrupted_status.go`): without it the conversation would be shown
//! as running for ever, because its status is worked out from its entries.

use serde_json::Value;

use crate::cancel::metadata_entry;
use crate::go_decode::members;
use crate::history::{ConversationFile, HistoryEntry, Timestamp};
use crate::shell_circuit::lower;

/// What the restart pass gives as the reason.
pub const RESTART_REASON: &str = "local assistant restarted while this turn was still running";

/// The entry that ends a turn as interrupted. It sets no replay policy: that
/// is only for cancelled turns, and an interrupted turn's history is kept.
pub fn new_interrupted_entry(turn_seq: i64, request_id: &str, reason: &str) -> HistoryEntry {
    metadata_entry(
        turn_seq,
        request_id,
        "control",
        &serde_json::json!({"status": "interrupted", "reason": reason}),
    )
}

/// The reason in an interrupted mark, or `None` for any other entry.
pub fn interrupted_entry_reason(entry: &HistoryEntry) -> Option<String> {
    if entry.kind.trim() != "metadata" {
        return None;
    }
    let text = entry.payload.as_ref()?.get();
    let Ok(Value::Object(_)) = serde_json::from_str::<Value>(text) else {
        return None;
    };
    let (mut kind, mut value) = (Value::Null, Value::Null);
    for (name, raw) in members(text) {
        let parsed: Value = serde_json::from_str(raw.get()).ok()?;
        match lower(&name).as_str() {
            "type" => kind = parsed,
            "value" => value = parsed,
            _ => {}
        }
    }
    // A value of the wrong type fails Go's decoding of the whole payload.
    let kind = match kind {
        Value::Null => "",
        Value::String(ref text) => text.as_str(),
        _ => return None,
    };
    let map = match value {
        Value::Null => None,
        Value::Object(map) => Some(map),
        _ => return None,
    };
    if kind.trim() != "control" {
        return None;
    }
    let read = |key: &str| {
        map.as_ref()
            .and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if read("status") != "interrupted" {
        return None;
    }
    Some(read("reason"))
}

/// Whether a stored loop status is one a dead process leaves behind.
pub fn loop_status_is_stale(status: &str) -> bool {
    matches!(
        status.trim().to_lowercase().as_str(),
        "running" | "waiting_tool"
    )
}

/// The entries that mark the conversation interrupted, if it is still shown
/// as running. At start-up (`require_idle`) a conversation touched since this
/// process began is left alone: it belongs to this process or to another
/// instance that is still running.
pub fn interrupt_entries(
    conversation: &ConversationFile,
    require_idle: bool,
    process_started_at: Timestamp,
    reason: &str,
) -> Vec<HistoryEntry> {
    if !loop_status_is_stale(&conversation.current_loop_status) {
        return Vec::new();
    }
    let request_id = conversation.current_request_id.trim();
    if request_id.is_empty() {
        return Vec::new();
    }
    if require_idle && conversation.updated_at >= process_started_at {
        return Vec::new();
    }
    vec![new_interrupted_entry(
        conversation.current_turn_seq,
        request_id,
        reason,
    )]
}

/// The check made before the conversation is locked: a stale status, not
/// touched since this process began, with no live stream for its request.
pub fn stale_needs_interrupt(
    conversation: &ConversationFile,
    process_started_at: Timestamp,
    has_active_stream: impl Fn(&str) -> bool,
) -> bool {
    if !loop_status_is_stale(&conversation.current_loop_status)
        || conversation.updated_at >= process_started_at
    {
        return false;
    }
    let request_id = conversation.current_request_id.trim();
    !request_id.is_empty() && !has_active_stream(request_id)
}
