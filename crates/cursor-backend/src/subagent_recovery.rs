//! What to do when a subagent pass stops with no visible text after tool
//! results (Go `handleSubagentEmptyStopAfterToolResult`, decision part).

use crate::entries::{prompt_context_entry, wrap_system_reminder};
use crate::history::HistoryEntry;

pub const EMPTY_STOP_SOURCE: &str = "subagent_empty_stop_recovery";
pub const EMPTY_STOP_ERROR_TEXT: &str = "subagent returned empty response after tool result";
pub const EMPTY_STOP_TERMINAL_CODE: &str = "empty_response";

pub fn recovery_text() -> &'static str {
    "During this subagent turn, a prior provider pass stopped after tool results without visible assistant output. Continue from the latest tool result and return a concise investigation result for the parent. Only call another allowed read-only tool if necessary."
}

#[derive(Debug)]
pub enum Decision {
    /// Not this case; the normal done plan applies.
    NotApplicable,
    /// A recovery note was already added this turn: fail the stream.
    Fail,
    /// Append this note, then resume the provider.
    Recover(Box<HistoryEntry>),
}

pub fn current_turn_has_tool_result(entries: &[HistoryEntry], turn_seq: i64) -> bool {
    turn_seq > 0
        && entries
            .iter()
            .any(|e| e.turn_seq == turn_seq && e.kind.trim() == "tool_result")
}

pub fn current_turn_has_prompt_context_source(
    entries: &[HistoryEntry],
    turn_seq: i64,
    source: &str,
) -> bool {
    let want = source.trim();
    if turn_seq <= 0 || want.is_empty() {
        return false;
    }
    entries
        .iter()
        .filter(|e| e.turn_seq == turn_seq && e.kind.trim() == "prompt_context")
        .any(|e| {
            let Some(raw) = e.payload.as_ref() else {
                return false;
            };
            serde_json::from_str::<serde_json::Value>(raw.get())
                .ok()
                .and_then(|v| v.get("source").and_then(|s| s.as_str().map(str::to_owned)))
                .is_some_and(|s| s.trim() == want)
        })
}

pub fn decide(
    finish_reason: &str,
    text: &str,
    subagent_type_name: &str,
    entries: &[HistoryEntry],
    turn_seq: i64,
    request_id: &str,
) -> Decision {
    if finish_reason.trim() != "stop" || !text.trim().is_empty() {
        return Decision::NotApplicable;
    }
    if subagent_type_name.trim().is_empty() || !current_turn_has_tool_result(entries, turn_seq) {
        return Decision::NotApplicable;
    }
    if current_turn_has_prompt_context_source(entries, turn_seq, EMPTY_STOP_SOURCE) {
        return Decision::Fail;
    }
    Decision::Recover(Box::new(prompt_context_entry(
        turn_seq,
        request_id,
        EMPTY_STOP_SOURCE,
        "user",
        &wrap_system_reminder(recovery_text()),
    )))
}

pub const MAX_OUTPUT_TOKENS_SOURCE: &str = "max_output_tokens_recovery";
pub const MAX_OUTPUT_TOKENS_RECOVERY_MIN_BUDGET: i64 = 32768;

pub use crate::done::is_max_output_tokens_truncation;

pub fn max_output_tokens_recovery_text() -> &'static str {
    "上一轮回复因输出 token 上限被截断（max_output_tokens），只产出了思考过程，没有可见正文或工具调用。请基于本轮任务直接给出简洁的可见回复，或发起必要的工具调用，不要只输出思考内容。"
}

/// The budget floor for the continuation pass: fixed, never lowered.
pub fn next_recovery_floor(previous_max_tokens: i64) -> i64 {
    if previous_max_tokens < MAX_OUTPUT_TOKENS_RECOVERY_MIN_BUDGET {
        MAX_OUTPUT_TOKENS_RECOVERY_MIN_BUDGET
    } else {
        previous_max_tokens
    }
}

#[derive(Debug)]
pub enum TruncationRecovery {
    /// Already done this turn: close normally.
    NotApplicable,
    /// Append the note and raise the floor, then resume.
    Recover {
        entry: Box<HistoryEntry>,
        floor: i64,
    },
}

pub fn decide_max_output_tokens(
    entries: &[HistoryEntry],
    turn_seq: i64,
    request_id: &str,
    previous_max_tokens: i64,
) -> TruncationRecovery {
    if current_turn_has_prompt_context_source(entries, turn_seq, MAX_OUTPUT_TOKENS_SOURCE) {
        return TruncationRecovery::NotApplicable;
    }
    TruncationRecovery::Recover {
        entry: Box::new(prompt_context_entry(
            turn_seq,
            request_id,
            MAX_OUTPUT_TOKENS_SOURCE,
            "user",
            &wrap_system_reminder(max_output_tokens_recovery_text()),
        )),
        floor: next_recovery_floor(previous_max_tokens),
    }
}
