//! Turns what the client sends and what has happened so far into the messages
//! a model is given.
//!
//! Port of the parts of `internal/backend/agent/prompt` still in use.

mod context;
mod history;
mod replay;
mod user;

pub use context::{SKILL_USAGE_INSTRUCTIONS, request_context_messages};
pub use history::{decode, encode};
pub use replay::{
    legacy_step_messages, tool_call_descriptor, tool_call_messages, tool_result_message,
};
pub use user::{cursor_commands_message, user_message};

use crate::model::types::Message;

fn message(role: &str, content: impl Into<String>) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Default::default()
    }
}

fn escape_xml(value: &str) -> String {
    value
        .trim()
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A message as compact JSON with sorted keys, empty if it has no JSON form.
fn proto_json<M: prost::Message + prost::Name>(message: &M) -> String {
    cursor_proto::to_json(message)
        .map(|value| crate::model::go_json::encode(&value))
        .unwrap_or_default()
}
