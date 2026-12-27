//! Reading the supervisor model's one-line verdict on a delegated worker
//! (Go `decodeSupervisorDecision`). The time the decision was made is left to
//! the caller.

use serde_json::Value;

use crate::go_fmt::quoted;
use crate::skill_store::go_lower;

/// The longest output taken.
pub const MAX_DECISION_BYTES: usize = 16 * 1024;
/// The longest correction taken.
pub const MAX_CORRECTION_BYTES: usize = 4 * 1024;

/// What the supervisor decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub kind: String,
    pub reason: String,
    pub summary: String,
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Whether `kind` is one of `allowed` (anything goes when none are named).
pub fn action_allowed(kind: &str, allowed: &[String]) -> bool {
    if kind.is_empty() {
        return false;
    }
    if allowed.is_empty() {
        return true;
    }
    allowed.iter().any(|item| item.trim() == kind.trim())
}

/// The first JSON value of `raw` and what follows it.
fn first_value(raw: &str) -> Result<(Value, &str), String> {
    let mut stream = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    match stream.next() {
        Some(Ok(value)) => Ok((value, &raw[stream.byte_offset()..])),
        Some(Err(error)) if error.is_eof() => Err("unexpected EOF".to_owned()),
        Some(Err(error)) => Err(error.to_string()),
        None => Err("EOF".to_owned()),
    }
}

/// Read the decision out of the model's `raw` output.
pub fn decode(raw: &str, allowed: &[String]) -> Result<Decision, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("supervisor returned empty output".into());
    }
    if raw.len() > MAX_DECISION_BYTES {
        return Err(format!(
            "supervisor decision exceeded {MAX_DECISION_BYTES} bytes"
        ));
    }
    let (value, rest) =
        first_value(raw).map_err(|detail| format!("decode supervisor decision: {detail}"))?;
    let (mut kind, mut reason, mut summary) = (String::new(), String::new(), String::new());
    let mut first_error: Option<String> = None;
    match &value {
        Value::Null => {}
        Value::Object(_) => {
            for (name, member) in crate::go_decode::members(&raw[..raw.len() - rest.len()]) {
                let field = go_lower(&name);
                let slot = match field.as_str() {
                    "kind" => &mut kind,
                    "reason" => &mut reason,
                    "summary" => &mut summary,
                    _ => {
                        first_error.get_or_insert_with(|| {
                            format!("json: unknown field {}", quoted(&name))
                        });
                        continue;
                    }
                };
                let member: Value = serde_json::from_str(member.get()).unwrap_or(Value::Null);
                match member {
                    Value::String(text) => *slot = text,
                    Value::Null => {}
                    other => {
                        first_error.get_or_insert_with(|| {
                            format!(
                                "json: cannot unmarshal {} into Go struct field payload.{field} of type string",
                                kind_of(&other)
                            )
                        });
                    }
                }
            }
        }
        other => {
            first_error = Some(format!(
                "json: cannot unmarshal {} into Go value of type forwarder.payload",
                kind_of(other)
            ));
        }
    }
    if let Some(error) = first_error {
        return Err(format!("decode supervisor decision: {error}"));
    }
    if !rest.trim().is_empty() {
        return Err(match first_value(rest) {
            Ok(_) => "supervisor returned trailing JSON content".to_owned(),
            Err(detail) => format!("supervisor returned trailing JSON content: {detail}"),
        });
    }
    let kind = go_lower(kind.trim()).trim().to_owned();
    let reason = reason.trim().to_owned();
    let mut summary = summary.trim().to_owned();
    if kind.is_empty() {
        return Err("supervisor decision kind is invalid".into());
    }
    if !action_allowed(&kind, allowed) {
        return Err(format!(
            "supervisor decision kind {} is not allowed",
            quoted(&kind)
        ));
    }
    if reason.is_empty() {
        return Err("supervisor decision reason is required".into());
    }
    if summary.is_empty() && (kind == "reassign" || kind == "escalate") {
        summary = reason.clone();
    }
    if kind == "correct" {
        if summary.is_empty() {
            return Err("supervisor correction summary is required".into());
        }
        if summary.len() > MAX_CORRECTION_BYTES {
            return Err(format!(
                "supervisor correction exceeded {MAX_CORRECTION_BYTES} bytes"
            ));
        }
    }
    Ok(Decision {
        kind,
        reason,
        summary,
    })
}

fn allowed_names(allowed: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = allowed
        .iter()
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect();
    if parts.is_empty() {
        parts.push("accept".into());
    }
    parts
}

/// The instructions the supervisor model is given.
pub fn system_prompt(allowed: &[String]) -> String {
    let parts = allowed_names(allowed);
    format!(
        "You supervise delegated workers. Return exactly one JSON object with keys kind, reason, and summary. kind must be one of: {}. reason must be concise and non-empty. summary must stay concise; when kind is correct, reassign, or escalate it should contain only the correction instructions.",
        parts.join(", ")
    )
}

/// What the supervisor is shown about one worker.
#[derive(Clone, Debug, Default)]
pub struct ReviewInput {
    pub aggregate_id: String,
    pub task_id: String,
    pub parent_exec_id: String,
    pub provider_pass: i64,
    pub model_name: String,
    pub model_id: String,
    pub model_group_id: String,
    pub status: String,
    pub round: i64,
    pub goal: String,
    pub scope: String,
    pub role: String,
    pub expected_output: String,
    pub done_criteria: Vec<String>,
    pub phase: String,
    pub progress_summary: String,
    pub blocker: String,
    pub recent_tool_names: Vec<String>,
    pub changed_files: Vec<String>,
    /// The issue's code and summary, if one was detected.
    pub issue: Option<(String, String)>,
    pub output: String,
    pub error: String,
    pub allowed: Vec<String>,
}

/// The message about the worker the supervisor is asked to judge.
pub fn review_prompt(input: &ReviewInput) -> String {
    let issue = match &input.issue {
        None => "none".to_owned(),
        Some((code, summary)) => {
            let summary = summary.trim();
            let code = code.trim();
            if code.is_empty() {
                summary.to_owned()
            } else {
                format!("{code}: {summary}")
            }
        }
    };
    let model = if input.model_name.trim().is_empty() {
        input.model_id.trim()
    } else {
        input.model_name.trim()
    };
    let output = crate::tool_result_replay::truncate_text("Supervisor", input.output.trim(), 3072);
    let error =
        crate::tool_result_replay::truncate_text("Supervisor error", input.error.trim(), 2048);
    format!(
        "Aggregate ID: {}\nTask ID: {}\nParent exec ID: {}\nProvider pass: {}\nWorker model: {}\nWorker group: {}\nWorker status: {}\nRound: {}\nGoal: {}\nScope: {}\nRole: {}\nExpected output: {}\nDone criteria: {}\nCheckpoint phase: {}\nCheckpoint progress: {}\nCheckpoint blocker: {}\nRecent tools: {}\nChanged files: {}\nDetected issue: {}\nWorker output summary:\n{}\nWorker error summary:\n{}\nAllowed decisions: {}.",
        input.aggregate_id.trim(),
        input.task_id.trim(),
        input.parent_exec_id.trim(),
        input.provider_pass,
        model,
        input.model_group_id.trim(),
        input.status.trim(),
        input.round,
        input.goal.trim(),
        input.scope.trim(),
        input.role.trim(),
        input.expected_output.trim(),
        input.done_criteria.join("; "),
        input.phase.trim(),
        input.progress_summary.trim(),
        input.blocker.trim(),
        input.recent_tool_names.join(", "),
        input.changed_files.join(", "),
        issue,
        output,
        error,
        allowed_names(&input.allowed).join(", "),
    )
}

/// A failure of the review, cleaned and cut to 512 bytes for the log.
pub fn bounded_error(message: &str) -> String {
    let cleaned = crate::delegation_sanitize::sanitize_text(message, "");
    crate::tool_result_replay::truncate_text("Supervisor review error", cleaned.trim(), 512)
}
