//! What is checked, and in what order, before a tool call is dispatched.
//!
//! A call can be turned away by the Shell breaker, by the repeat counter,
//! or by the mode it is made in. One that gets past these is handed to the
//! handler for its kind.

use cursor_proto::agent::v1::AgentMode;

use crate::shell_circuit::{self, Circuit, LocalBlock};
use crate::tool::{self, DoomLoop, DoomLoopCounter, Route};
use crate::tool_catalog;

/// Who runs a call that was let through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handler {
    /// The edit that reads a file, patches it and writes it back.
    PatchEdit,
    /// Writing a file.
    Write,
    /// Any other tool, by how it is run.
    Route(Route),
}

/// What happens to a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Shell is off for the rest of the turn.
    ShellBlocked(LocalBlock),
    /// The same call has been made too often. It is answered with this and
    /// the turn ends.
    RepeatStop(String),
    /// The mode does not offer the tool. The call is answered with this.
    NotAllowed(String),
    /// The call goes on.
    Proceed {
        /// An inspect subagent's Shell has to pass the read-only check first.
        readonly_shell_check: bool,
        handler: Handler,
    },
}

/// The decision, and a note for the model when it is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub outcome: Outcome,
    /// Put in front of the model on its next pass.
    pub notice: Option<String>,
}

/// What a call is.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    pub tool_name: &'a str,
    /// What identifies it among calls of the same tool: see `tool_signature`.
    pub signature: &'a str,
    pub mode: AgentMode,
    /// The subagent type of a child conversation, empty for a top-level one.
    pub subagent_type: &'a str,
}

/// Decide what to do with a call. `circuit` is how Shell stands this turn.
pub fn decide(call: Call<'_>, circuit: &Circuit, counter: &mut DoomLoopCounter) -> Decision {
    let tool = call.tool_name.trim();
    if tool == "Shell" && circuit.open {
        return Decision {
            outcome: Outcome::ShellBlocked(shell_circuit::local_block(circuit)),
            notice: None,
        };
    }
    let mut notice = None;
    match counter.observe(tool, call.signature) {
        DoomLoop::Stop { count } => {
            return Decision {
                outcome: Outcome::RepeatStop(tool::doom_loop_error(tool, count)),
                notice: None,
            };
        }
        DoomLoop::Warn { count } => notice = Some(tool::doom_loop_notice(tool, count)),
        DoomLoop::None => {}
    }
    if !tool_catalog::is_allowed_in_mode(call.mode, call.subagent_type, tool) {
        return Decision {
            outcome: Outcome::NotAllowed(format!(
                "tool invocation is not enabled in mode {}: {}",
                call.mode.as_str_name(),
                call.tool_name
            )),
            notice,
        };
    }
    let readonly_shell_check =
        tool == "Shell" && !call.subagent_type.trim().is_empty() && call.mode == AgentMode::Plan;
    let handler = match tool {
        "PatchEdit" => Handler::PatchEdit,
        "Write" => Handler::Write,
        _ => Handler::Route(tool::route(tool)),
    };
    Decision {
        outcome: Outcome::Proceed {
            readonly_shell_check,
            handler,
        },
        notice,
    }
}

/// What an inspect Shell call that failed the read-only check is answered
/// with once the breaker has opened on it.
pub fn opened_circuit_message(cause: &str) -> String {
    format!(
        "{cause}. Do not retry this Shell command this turn — the same deterministic validation error will repeat and Shell is now blocked; use Read/Grep/Glob instead or report the blocker"
    )
}

/// What the model reads when a tool call failed before it was dispatched
/// (Go's `formatPreDispatchToolError`). `invalid_arguments` is true when the
/// cause was a malformed argument list, which earns a hint to fix and retry.
pub fn pre_dispatch_error_text(tool_name: &str, cause: &str, invalid_arguments: bool) -> String {
    let tool = match tool_name.trim() {
        "" => "Tool",
        name => name,
    };
    let message = match cause.trim() {
        "" => "unknown error",
        text => text,
    };
    if invalid_arguments {
        format!("{tool} error: {message}。请修正参数后重试（参考该工具的参数结构说明）")
    } else {
        format!("{tool} error: {message}")
    }
}
