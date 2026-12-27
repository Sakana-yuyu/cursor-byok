//! What is done with the answer to a question put to the user (Go
//! `handleInteractionResult` and its neighbours), as far as it is a decision.

use std::time::Duration;

use serde_json::json;

use crate::exec_result::{Record, record_for};
use crate::model::go_json;
use crate::pending::{resumes_after_interaction, tool_for_interaction};

/// How long the user has to answer before the question is let go.
pub const INTERACTION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Why an answer for no question is let go or not.
pub fn missing_error(recently_completed: bool) -> Option<&'static str> {
    (!recently_completed).then_some("pending interaction not found")
}

/// What an answer leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan<'a> {
    pub record: Record<'a>,
    /// The turn is finished once the answer is in, instead of the provider
    /// being asked again.
    pub complete_after: bool,
    /// The call is a mode switch that was approved or not.
    pub has_tool_call: bool,
}

pub fn plan<'a>(
    interaction_kind: &str,
    has_tool_call: bool,
    result_tool_call_id: &'a str,
    pending_tool_call_id: &'a str,
    payload: &str,
) -> Plan<'a> {
    Plan {
        record: record_for(
            has_tool_call,
            result_tool_call_id,
            pending_tool_call_id,
            payload,
        ),
        complete_after: !resumes_after_interaction(interaction_kind),
        has_tool_call,
    }
}

/// The answer given to the provider for a question the user did not answer in
/// time.
pub fn timeout_payload(interaction_id: &str, interaction_kind: &str, reason: &str) -> String {
    let tool = tool_for_interaction(interaction_kind);
    let detail = format!(
        "[interaction watchdog] {tool} timed out waiting for user response after 15m0s (interaction_id={interaction_id}, reason={reason})"
    );
    go_json::encode(&json!({
        "status": "timeout",
        "detail": detail,
        "reason": reason,
        "kind": interaction_kind.trim(),
        "timeout": "15m0s",
    }))
}

/// Tools run on the spot, without the client.
pub fn is_immediate_native_tool(name: &str) -> bool {
    matches!(
        name.trim(),
        "GenerateImage" | "AwaitShell" | "SeeImage" | "send_final_summary" | "UpdateCurrentStep"
    )
}

/// Tools that read or write what the turn keeps for itself.
pub fn is_local_state_tool(name: &str) -> bool {
    matches!(name.trim(), "TodoWrite" | "ReadTodos")
}
