//! `UpdateCurrentStep`: a subagent saying what it is doing now, shown on the
//! Task card of the conversation that started it.
//!
//! Unlike `send_final_summary` it does not end the turn: the model goes on
//! with its work once the step is recorded.

use crate::readonly_shell::{decode_args_map, read_string};

/// The tool's name as the model calls it.
pub const TOOL_NAME: &str = "UpdateCurrentStep";

/// What the call carries. Only the step is required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub current_step: String,
    pub final_summary: Option<String>,
    pub completed_subtitle: Option<String>,
}

fn non_empty(text: String) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Read the arguments. Each name may be written with underscores or in
/// camel case. The client takes the step for the label on the card, so an
/// empty one is refused.
pub fn decode_args(raw: &str) -> Result<Args, String> {
    let decoded = decode_args_map(raw)?;
    let Some(current_step) = non_empty(read_string(&decoded, &["current_step", "currentStep"]))
    else {
        return Err("UpdateCurrentStep requires a non-empty current_step".into());
    };
    Ok(Args {
        current_step,
        final_summary: non_empty(read_string(&decoded, &["final_summary", "finalSummary"])),
        completed_subtitle: non_empty(read_string(
            &decoded,
            &["completed_subtitle", "completedSubtitle"],
        )),
    })
}

/// What the model is told once the step is recorded. The status comes first:
/// a result that is too long is cut at its end.
pub fn success_payload(current_step: &str) -> String {
    format!("progress recorded: {}", current_step.trim())
}

/// What the model is told when the update was refused.
pub fn error_payload(message: &str) -> String {
    let text = message.trim();
    let text = if text.is_empty() {
        "progress update failed"
    } else {
        text
    };
    format!("progress update rejected: {text}")
}

/// The key under which a Task's progress is kept: the id of the Task call,
/// with the line breaks the client's own ids carry taken out.
pub fn state_key(parent_tool_call_id: &str) -> String {
    parent_tool_call_id.trim().replace('\n', "")
}

/// Go `projectCommunicateUpdateTurnState`: the Task card's progress state
/// rebuilt from a subagent conversation's history. Every recorded step
/// joins the history in order; the final summary and the completed
/// subtitle are the last call that carried one. A conversation without a
/// single recorded step has no state at all.
pub fn project_turn_state(
    conversation: &crate::history::ConversationFile,
) -> Option<cursor_proto::agent::v1::CommunicateUpdateTurnState> {
    use cursor_proto::agent::v1 as agent;

    // Go's cheap pre-filter: the payload must mention the tool before the
    // full decode is spent on it — checkpoints walk the whole history.
    let marker = format!("\"tool_name\":\"{TOOL_NAME}\"");
    let mut state = agent::CommunicateUpdateTurnState::default();
    for entry in &conversation.entries {
        if entry.kind.trim() != "tool_result" {
            continue;
        }
        let Some(raw) = &entry.payload else {
            continue;
        };
        if !raw.get().contains(&marker) {
            continue;
        }
        let payload: serde_json::Value = match serde_json::from_str(raw.get()) {
            Ok(payload) => payload,
            Err(_) => continue,
        };
        if payload["tool_name"].as_str().map(str::trim) != Some(TOOL_NAME) {
            continue;
        }
        // Go's payload field is a json.RawMessage: the call is embedded as
        // an object, not quoted into a string.
        let tool_call_value = &payload["tool_call"];
        if tool_call_value.is_null() {
            continue;
        }
        let tool_call_text = match tool_call_value.as_str() {
            Some(text) => text.to_owned(),
            None => tool_call_value.to_string(),
        };
        if tool_call_text.is_empty() {
            continue;
        }
        let tool_call = crate::history::transcript::upgraded_tool_call(&tool_call_text).ok();
        let Some(agent::tool_call::Tool::CommunicateUpdateToolCall(call)) =
            tool_call.and_then(|call| call.tool)
        else {
            continue;
        };
        // Go's `Get*` accessors read a nil optional as the zero value.
        let step = call
            .args
            .as_ref()
            .and_then(|args| args.current_step.as_deref())
            .unwrap_or_default()
            .trim()
            .to_owned();
        if step.is_empty() {
            continue;
        }
        let message_index = call
            .result
            .as_ref()
            .and_then(|result| result.result.as_ref())
            .and_then(|result| match result {
                agent::communicate_update_result::Result::Success(success) => {
                    Some(success.message_index)
                }
                _ => None,
            })
            .unwrap_or_default();
        state.history.push(agent::CommunicateUpdateHistoryEntry {
            step,
            message_index,
        });
        if let Some(args) = &call.args {
            if let Some(summary) = args
                .final_summary
                .as_deref()
                .map(str::trim)
                .filter(|summary| !summary.is_empty())
            {
                state.final_summary = Some(summary.to_owned());
            }
            if let Some(subtitle) = args
                .completed_subtitle
                .as_deref()
                .map(str::trim)
                .filter(|subtitle| !subtitle.is_empty())
            {
                state.completed_subtitle = Some(subtitle.to_owned());
            }
        }
    }
    (!state.history.is_empty()).then_some(state)
}
