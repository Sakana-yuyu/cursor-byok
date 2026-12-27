//! The decisions around starting and finishing a delegated Task that need
//! nothing of the running service (Go `delegation_multitask.go`).

use cursor_proto::agent::v1::SubagentRunStatus;
use serde_json::{Value, json};

use crate::delegation_sanitize::sanitize_text;
use crate::model::go_json;

/// The title of a delegated run's card.
pub const RUN_TITLE: &str = "委派任务";

/// A read-only tool whose use makes Multitask delegate by itself.
pub fn is_exploration_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.trim(),
        "Ls" | "Glob" | "Grep" | "Read" | "ReadLints"
    )
}

/// Whether a request is worth delegating on its own: not a greeting.
pub fn is_automatic_request(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 12 {
        return false;
    }
    !matches!(
        trimmed.to_lowercase().as_str(),
        "hi" | "hello" | "你好" | "嗨"
    )
}

/// The arguments of the Task started in place of the model's own.
pub fn automatic_task_args(prompt: &str) -> String {
    go_json::encode(&json!({
        "description": "Automatically delegated Multitask exploration",
        "prompt": prompt,
        "subagent_type": "explore",
        "readonly": true,
    }))
}

fn summary(payload: &str) -> (String, String) {
    let value: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    (text("status"), text("error"))
}

/// How a delegated batch ended, as its card shows it.
pub fn result_run_status(payload: &str) -> SubagentRunStatus {
    match summary(payload).0.as_str() {
        "completed" | "partial_success" => SubagentRunStatus::Success,
        "canceled" => SubagentRunStatus::Aborted,
        _ => SubagentRunStatus::Error,
    }
}

/// Why a batch failed, empty when it did not.
pub fn result_run_detail(payload: &str) -> String {
    let (status, error) = summary(payload);
    if matches!(status.as_str(), "completed" | "partial_success") {
        return String::new();
    }
    sanitize_text(&error, "")
}
