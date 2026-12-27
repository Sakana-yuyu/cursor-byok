//! How a Task call looks to the client and when a failed native subagent is
//! tried again (Go `actor_subagent_display.go`, `native_subagent_retry.go`).

use cursor_core::agentcore::lookup_subagent_model_override;
use cursor_proto::agent::v1::{SubagentType, ToolCall, subagent_type, tool_call};
use serde_json::Value;

/// How many times a native subagent is started again after a failure that
/// is the upstream's: two, so at most three tries.
pub const TRANSIENT_RETRY_MAX: i64 = 2;

/// Whether an error is the upstream or relay failing briefly (timeout, 5xx,
/// refused connection, a stream cut off), not the subagent's own mistake.
pub fn is_transient_failure(error_text: &str) -> bool {
    let text = crate::skill_store::go_lower(error_text.trim());
    [
        "request_timeout",
        "stream disconnected before completion",
        "stream closed before response.completed",
        "connection refused",
        "upstream connect",
        "stream idle timeout",
        "status=500",
        "status=502",
        "status=503",
        "status=504",
        "status=529",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// The name a Task's subagent type is known by to the overrides.
pub fn type_name_for_display(subagent_type: Option<&SubagentType>) -> String {
    match subagent_type.and_then(|t| t.r#type.as_ref()) {
        Some(subagent_type::Type::Explore(_)) => "explore".into(),
        Some(subagent_type::Type::BrowserUse(_)) => "browser-use".into(),
        Some(subagent_type::Type::Shell(_)) => "shell".into(),
        Some(subagent_type::Type::Custom(custom)) => custom.name.trim().to_string(),
        _ => String::new(),
    }
}

/// The model to show for a Task: the override's, the parent's when it says
/// inherit or there is none, and nothing when the type is disabled.
/// `overrides` maps a type to its selection as `cursor_core` reads it.
pub fn effective_display_model(
    subagent_type: &str,
    parent_model: &str,
    overrides: &Value,
) -> String {
    if let Ok(found) = lookup_subagent_model_override(overrides.clone(), subagent_type.to_string())
        && found[2] == true
    {
        let text = |key: &str| {
            found[0][key]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        match text("selection").as_str() {
            "model" => return text("model_id"),
            "inherit" => return parent_model.trim().to_string(),
            "disabled" => return String::new(),
            _ => {}
        }
    }
    parent_model.trim().to_string()
}

/// A copy of the overrides with each key trimmed (Go
/// `cloneSubagentModelOverrides`); where two keys trim to the same one, Go
/// keeps whichever it visits last, and this keeps the later in key order.
pub fn clone_overrides(overrides: &Value) -> Value {
    let Some(map) = overrides.as_object().filter(|map| !map.is_empty()) else {
        return Value::Null;
    };
    Value::Object(
        map.iter()
            .map(|(key, value)| (key.trim().to_string(), value.clone()))
            .collect(),
    )
}

/// A Task call with the model it will really run on filled in, for the
/// client to show; any other call is returned as it is.
pub fn rewrite_task_for_display(
    call: &ToolCall,
    parent_model: &str,
    overrides: &Value,
) -> ToolCall {
    let Some(tool_call::Tool::TaskToolCall(task)) = &call.tool else {
        return call.clone();
    };
    let Some(args) = &task.args else {
        return call.clone();
    };
    let kind = type_name_for_display(args.subagent_type.as_ref());
    let model = effective_display_model(&kind, parent_model, &clone_overrides(overrides));
    if model.is_empty() {
        return call.clone();
    }
    let mut rewritten = call.clone();
    if let Some(tool_call::Tool::TaskToolCall(task)) = &mut rewritten.tool
        && let Some(args) = &mut task.args
    {
        args.model = Some(model);
    }
    rewritten
}
