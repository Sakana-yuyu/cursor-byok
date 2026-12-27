//! What is done, and in what order, with an exec's result (Go
//! `handleExecResult`), as far as it is a decision and not a call into a
//! subsystem.

use crate::cancel::first_non_empty;

/// How a result for an exec that is not pending gets let go, tried in this
/// order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// A backgrounded subagent's last word, taken in quietly.
    AbsorbedSubagent,
    /// A backgrounded shell's.
    AbsorbedBackgroundShell,
    /// A shell's, that was being watched.
    AbsorbedShell,
    /// A report on an exec that was completed a moment ago.
    Ignored,
    /// Nothing knows the exec.
    NotFound,
}

/// What each way of taking a result in found, in the order they are tried.
#[derive(Clone, Copy, Debug, Default)]
pub struct MissingFacts {
    pub subagent: bool,
    pub background_shell: bool,
    pub shell: bool,
    pub recently_completed: bool,
}

impl Missing {
    pub fn decide(facts: MissingFacts) -> Self {
        if facts.subagent {
            Self::AbsorbedSubagent
        } else if facts.background_shell {
            Self::AbsorbedBackgroundShell
        } else if facts.shell {
            Self::AbsorbedShell
        } else if facts.recently_completed {
            Self::Ignored
        } else {
            Self::NotFound
        }
    }

    /// The error a result no one knows is answered with.
    pub const NOT_FOUND_ERROR: &'static str = "pending exec not found";
}

/// Whether the result carried a different message id than the exec was
/// opened with, though the exec id matched: accepted, and only noted.
pub fn identity_mismatch(
    exec_id: &str,
    received_message_id: u32,
    expected_message_id: u32,
) -> bool {
    !exec_id.trim().is_empty()
        && received_message_id != 0
        && expected_message_id != 0
        && received_message_id != expected_message_id
}

/// How the result is written to the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record<'a> {
    /// The client's own description of the call, under its id.
    Call {
        tool_call_id: &'a str,
    },
    /// Only text, under the exec's call id.
    Payload {
        tool_call_id: &'a str,
    },
    Nothing,
}

/// How a result is written to the conversation: as the client described
/// the call if it did, else as text if there is any.
pub fn record_for<'a>(
    has_tool_call: bool,
    result_tool_call_id: &'a str,
    pending_tool_call_id: &'a str,
    payload: &str,
) -> Record<'a> {
    if has_tool_call {
        Record::Call {
            tool_call_id: result_tool_call_id,
        }
    } else if !payload.trim().is_empty() {
        Record::Payload {
            tool_call_id: pending_tool_call_id,
        }
    } else {
        Record::Nothing
    }
}

/// What is known of a result that finishes an exec.
#[derive(Clone, Copy, Debug, Default)]
pub struct Finished<'a> {
    pub kind: &'a str,
    pub has_tool_call: bool,
    pub result_tool_call_id: &'a str,
    pub pending_tool_call_id: &'a str,
    pub payload: &'a str,
    pub shell_backgrounded: bool,
    pub subagent_failed: bool,
}

/// What a finished exec leads to, in the order it is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan<'a> {
    /// A shell's refusals are counted, to cut off a command that keeps being
    /// refused.
    pub count_shell_rejection: bool,
    /// How a subagent ended: `Some(failed)`.
    pub subagent_ended: Option<bool>,
    /// The result goes to what ran before compacting, not to the conversation.
    pub pre_compact_hook: bool,
    pub record: Record<'a>,
    /// The call a shell the user sent to the background is remembered by.
    pub background_shell_call: Option<&'a str>,
}

/// Plans what is done with the result of an exec that has finished.
pub fn plan<'a>(finished: Finished<'a>) -> Plan<'a> {
    let kind = finished.kind.trim();
    let background_shell_call = Some(first_non_empty([
        finished.result_tool_call_id,
        finished.pending_tool_call_id,
    ]))
    .filter(|id| kind == "shell" && finished.shell_backgrounded && !id.is_empty());
    let pre_compact_hook = kind == "execute_hook_pre_compact";
    let record = if pre_compact_hook {
        Record::Nothing
    } else {
        record_for(
            finished.has_tool_call,
            finished.result_tool_call_id,
            finished.pending_tool_call_id,
            finished.payload,
        )
    };
    Plan {
        count_shell_rejection: kind == "shell",
        subagent_ended: (kind == "subagent").then_some(finished.subagent_failed),
        pre_compact_hook,
        record,
        background_shell_call,
    }
}
