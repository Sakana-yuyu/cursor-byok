//! Small decisions made as a tool call is dispatched to the client (Go
//! `service_tool.go`).

use std::collections::HashSet;

use serde_json::json;

use crate::cancel::metadata_entry;
use crate::history::{HistoryEntry, Timestamp};

/// Whether the tool's start is left unsaid because the call was already shown
/// as it was being written.
pub fn should_suppress_started(
    tool_name: &str,
    call_id: &str,
    partial_call_ids: &HashSet<String>,
) -> bool {
    let call_id = call_id.trim();
    matches!(tool_name.trim(), "CreatePlan" | "GenerateImage")
        && !call_id.is_empty()
        && partial_call_ids.contains(call_id)
}

/// Whether the request goes out first, then the start, then the checkpoint:
/// quick tools that only need their whole arguments, so that the client does
/// not start timing them before the arguments are settled.
pub fn should_buffer_exec_dispatch(tool_name: &str) -> bool {
    matches!(tool_name.trim(), "Read" | "Grep" | "Glob")
}

/// What is known of an exec as it was sent out.
#[derive(Clone, Debug, Default)]
pub struct Dispatch<'a> {
    pub tool_call_id: &'a str,
    pub message_id: u32,
    pub exec_id: &'a str,
    pub exec_kind: &'a str,
    pub provider_pass: i32,
    pub tool_name: &'a str,
    pub model_call_id: &'a str,
    pub buffered: bool,
    pub started_emitted: bool,
    pub dispatch_order: &'a str,
    pub opened_at: Timestamp,
}

/// The history entry that tells how an exec was sent out.
pub fn exec_dispatch_entry(
    turn_seq: i64,
    request_id: &str,
    dispatch: &Dispatch<'_>,
) -> HistoryEntry {
    metadata_entry(
        turn_seq,
        request_id,
        "exec_dispatch",
        &json!({
            "tool_call_id": dispatch.tool_call_id,
            "message_id": dispatch.message_id,
            "exec_id": dispatch.exec_id,
            "exec_kind": dispatch.exec_kind,
            "provider_pass": dispatch.provider_pass,
            "tool_name": dispatch.tool_name.trim(),
            "model_call_id": dispatch.model_call_id,
            "buffered": dispatch.buffered,
            "started_emitted": dispatch.started_emitted,
            "dispatch_order": dispatch.dispatch_order.trim(),
            "opened_at": dispatch.opened_at,
        }),
    )
}

/// How many identical calls in a row make the turn tell the model to change
/// its approach.
pub const DOOM_LOOP_THRESHOLD: u32 = 3;
/// How many identical calls in a row end the turn.
pub const DOOM_LOOP_HARD_LIMIT: u32 = 5;

/// Whether the tool is run by sending an instruction to the client.
pub fn is_exec_tool(name: &str) -> bool {
    matches!(
        name.trim(),
        "Read"
            | "Write"
            | "PatchEdit"
            | "Delete"
            | "Shell"
            | "WriteShellStdin"
            | "ForceBackgroundShell"
            | "Grep"
            | "Glob"
            | "Ls"
            | "ReadLints"
            | "CallMcpTool"
            | "FetchMcpResource"
            | "Task"
            | "Fetch"
            | "GitDiff"
            | "GetMcpTools"
            | "SearchConversations"
            | "RecordScreen"
            | "ComputerUse"
            | "ForceBackgroundSubagent"
            | "SubagentAwait"
    )
}

/// Tools that wait for a long task and are asked again and again, with the
/// same arguments, by design.
pub fn is_polling_await_tool(name: &str) -> bool {
    matches!(name.trim(), "SubagentAwait" | "AwaitShell")
}

/// What repeating a call comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoomLoop {
    /// Nothing to do.
    None,
    /// The model is told to change its approach.
    Warn { count: u32 },
    /// The turn ends: the call is refused and the provider is not asked again.
    Stop { count: u32 },
}

/// Counts calls with the same signature, one after another.
#[derive(Clone, Debug, Default)]
pub struct DoomLoopCounter {
    last: Option<String>,
    counts: std::collections::HashMap<String, u32>,
}

impl DoomLoopCounter {
    /// Takes in a call. A different signature than the last call's starts the
    /// count over; polling tools are not counted.
    pub fn observe(&mut self, tool_name: &str, signature: &str) -> DoomLoop {
        if is_polling_await_tool(tool_name) {
            return DoomLoop::None;
        }
        if self.last.as_deref() != Some(signature) {
            self.counts.clear();
            self.last = Some(signature.to_owned());
        }
        let count = self.counts.entry(signature.to_owned()).or_insert(0);
        *count += 1;
        let count = *count;
        if count >= DOOM_LOOP_HARD_LIMIT {
            DoomLoop::Stop { count }
        } else if count == DOOM_LOOP_THRESHOLD {
            DoomLoop::Warn { count }
        } else {
            DoomLoop::None
        }
    }
}

/// The note put in front of the model after repeated calls.
pub fn doom_loop_notice(tool_name: &str, count: u32) -> String {
    format!(
        "[检测到 {} 以相同参数连续调用 {count} 次，请先阅读上次工具结果并改变策略]",
        tool_name.trim()
    )
}

/// The error a call that repeated too often is answered with.
pub fn doom_loop_error(tool_name: &str, count: u32) -> String {
    format!(
        "检测到 {} 以相同参数连续调用 {count} 次，已中断本轮：请先阅读之前的工具结果并改变策略",
        tool_name.trim()
    )
}

/// How a call is run, once it is known to be allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// An instruction to the client.
    Exec,
    /// A question to the user.
    Interaction,
    /// Run here, on what the turn keeps.
    LocalState,
    /// Run here, at once.
    ImmediateNative,
    /// No such tool.
    Unsupported,
}

/// How a tool is run.
pub fn route(tool_name: &str) -> Route {
    if is_exec_tool(tool_name) {
        Route::Exec
    } else if crate::pending::is_interaction_tool(tool_name) {
        Route::Interaction
    } else if crate::interaction_result::is_local_state_tool(tool_name) {
        Route::LocalState
    } else if crate::interaction_result::is_immediate_native_tool(tool_name) {
        Route::ImmediateNative
    } else {
        Route::Unsupported
    }
}
