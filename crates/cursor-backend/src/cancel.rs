//! Cancelling a turn: what the reason says, what the history is told, and
//! which of the execs waiting for the client are called off (Go
//! `handleCancelIntent`).

use serde_json::{Value, json};

use crate::history::HistoryEntry;
use crate::model::go_json;

/// The reason a cancel gets when the client gave none.
pub const DEFAULT_ENTRY_REASON: &str = "user aborted";
/// What the client is told of a cancel that gave no reason.
pub const DEFAULT_TERMINAL_MESSAGE: &str = "[canceled] User aborted request";
/// A replayed turn keeps what the user gave it, and loses what the model did.
pub const REPLAY_KEEP_STABLE_INPUT: &str = "keep_stable_input";
/// A replayed turn is dropped if nothing of it had begun.
pub const REPLAY_DROP_UNSTARTED: &str = "drop_unstarted_turn";
/// The state an exec the user moved to the background is in.
pub const EXEC_STATE_BACKGROUNDED: &str = "backgrounded";

/// The first of the texts that is not blank, trimmed; empty if none.
pub fn first_non_empty<'a>(texts: impl IntoIterator<Item = &'a str>) -> &'a str {
    texts
        .into_iter()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or("")
}

/// Whether the cancel is only a new message taking the place of the turn:
/// then work that goes on in the background is not stopped.
pub fn is_follow_up_reason(reason: &str) -> bool {
    matches!(
        reason.trim().to_lowercase().as_str(),
        "new_message_submitted" | "replaced_by_new_turn"
    )
}

/// What is kept of the turn when it is replayed after a cancel for this
/// reason.
pub fn replay_policy(reason: &str) -> &'static str {
    if reason
        .trim()
        .to_lowercase()
        .contains("superseded by newer request")
    {
        REPLAY_DROP_UNSTARTED
    } else {
        REPLAY_KEEP_STABLE_INPUT
    }
}

/// The reason written to the history.
pub fn entry_reason(reason: &str) -> &str {
    first_non_empty([reason, DEFAULT_ENTRY_REASON])
}

/// The message the stream ends with.
pub fn terminal_message(reason: &str) -> &str {
    first_non_empty([reason, DEFAULT_TERMINAL_MESSAGE])
}

/// The entry that tells the history the turn was cancelled, or, when it was
/// cut short by the client leaving, interrupted.
pub fn control_entry(
    turn_seq: i64,
    request_id: &str,
    reason: &str,
    interrupted: bool,
) -> HistoryEntry {
    let reason = entry_reason(reason);
    let value = if interrupted {
        json!({"status": "interrupted", "reason": reason})
    } else {
        json!({"status": "canceled", "reason": reason, "replay_policy": replay_policy(reason)})
    };
    metadata_entry(turn_seq, request_id, "control", &value)
}

/// An entry of kind `metadata`.
pub fn metadata_entry(
    turn_seq: i64,
    request_id: &str,
    event_type: &str,
    value: &Value,
) -> HistoryEntry {
    let payload = go_json::encode(&json!({"type": event_type, "value": value}));
    HistoryEntry {
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role: "system".into(),
        kind: "metadata".into(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// Whether the exec was moved to the background on purpose.
pub fn is_backgrounded(stream_state: &str) -> bool {
    stream_state.trim() == EXEC_STATE_BACKGROUNDED
}

/// Whether the exec is work handed to a subagent.
pub fn is_delegation_kind(exec_kind: &str) -> bool {
    matches!(exec_kind.trim(), "subagent" | "delegation_aggregate")
}

/// An exec waiting for the client.
#[derive(Clone, Copy, Debug)]
pub struct ExecView<'a> {
    pub exec_id: &'a str,
    pub kind: &'a str,
    pub stream_state: &'a str,
}

/// What a cancel does to an exec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecCancel {
    pub exec_id: String,
    /// The subagent it hands work to is cancelled, and its conversation
    /// interrupted.
    pub cancel_subagent: bool,
    /// The client is told to abort it.
    pub abort: bool,
}

/// What a cancel does to the execs that are waiting. One the user moved to
/// the background is not part of the turn and is left alone; the aggregate of
/// delegated work is not aborted on the client, its parts are cancelled on
/// their own.
pub fn plan_exec_cancels(execs: &[ExecView<'_>]) -> Vec<ExecCancel> {
    execs
        .iter()
        .filter(|exec| !is_backgrounded(exec.stream_state))
        .filter_map(|exec| {
            let kind = exec.kind.trim();
            let cancel_subagent = kind == "subagent";
            let abort = kind != "delegation_aggregate";
            (cancel_subagent || abort).then(|| ExecCancel {
                exec_id: exec.exec_id.to_owned(),
                cancel_subagent,
                abort,
            })
        })
        .collect()
}
