//! The entries a turn writes into the conversation's history to record what
//! happened around the messages (Go `service_history_entries.go`,
//! `await_shell_tool.go`).

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::cancel::{first_non_empty, metadata_entry};
use crate::history::HistoryEntry;
use crate::model::go_json;
use cursor_proto::agent::v1::AgentMode;

/// Where a request to switch mode came from, as it is recorded.
pub const SOURCE_CLIENT: &str = "client";
/// A shell the user backgrounded from the client's side.
pub const SOURCE_LOCAL_BACKGROUNDED: &str = "local_shell_backgrounded";

/// The name a mode is stored under; none for a mode that cannot be active.
pub fn mode_alias(mode: AgentMode) -> Option<&'static str> {
    match mode {
        AgentMode::Agent => Some("agent"),
        AgentMode::Ask => Some("ask"),
        AgentMode::Plan => Some("plan"),
        AgentMode::Debug => Some("debug"),
        AgentMode::Multitask => Some("multitask"),
        _ => None,
    }
}

/// The mode behind a stored name (Go `parseModeAlias`): unknown names
/// error rather than guessing.
pub fn parse_mode_alias(raw: &str) -> Result<AgentMode, String> {
    match raw.trim().to_lowercase().as_str() {
        "agent" => Ok(AgentMode::Agent),
        "ask" => Ok(AgentMode::Ask),
        "plan" => Ok(AgentMode::Plan),
        "debug" => Ok(AgentMode::Debug),
        "multitask" => Ok(AgentMode::Multitask),
        other => Err(format!("unsupported mode alias: {other:?}")),
    }
}

/// Records which mode the conversation is in. None for a mode with no name.
pub fn mode_entry(
    turn_seq: i64,
    request_id: &str,
    mode: AgentMode,
    explicit: bool,
    source: &str,
) -> Option<HistoryEntry> {
    let mut value = Map::new();
    value.insert("mode".into(), mode_alias(mode)?.into());
    if explicit {
        value.insert("explicit".into(), true.into());
    }
    let source = source.trim();
    if !source.is_empty() {
        value.insert("source".into(), source.into());
    }
    Some(metadata_entry(
        turn_seq,
        request_id,
        "mode",
        &Value::Object(value),
    ))
}

/// The wrapping of a note meant for the model.
pub fn wrap_system_reminder(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("<system_reminder>") && trimmed.ends_with("</system_reminder>") {
        return trimmed.to_owned();
    }
    format!("<system_reminder>\n{trimmed}\n</system_reminder>")
}

/// A note in the model's context, kept with the history.
pub fn prompt_context_entry(
    turn_seq: i64,
    request_id: &str,
    source: &str,
    role: &str,
    content: &str,
) -> HistoryEntry {
    let source = source.trim();
    let role = first_non_empty([role, "user"]);
    let content = content.trim();
    let hash = hex::encode(Sha256::digest(
        format!("{}\0{content}", role.trim()).as_bytes(),
    ));
    // Go writes a struct, so its fields keep this order.
    let mut payload = format!(
        r#"{{"source":{},"role":{},"content":{}"#,
        go_json::encode_str(source),
        go_json::encode_str(role),
        go_json::encode_str(content)
    );
    payload.push_str(&format!(
        r#","content_hash":{}}}"#,
        go_json::encode_str(&hash)
    ));
    HistoryEntry {
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role: "system".into(),
        kind: "prompt_context".into(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// The assistant text of a pass, with the reasoning metadata needed to
/// replay it (Go `newAssistantTextEntryWithProviderMetadata`). The payload
/// keeps the Go struct's field order.
#[allow(clippy::too_many_arguments)]
pub fn assistant_text_entry(
    turn_seq: i64,
    request_id: &str,
    text: &str,
    reasoning_content: &str,
    reasoning_signature: &str,
    reasoning_signature_source: &str,
    reasoning_item_id: &str,
    reasoning_status: &str,
    reasoning_summary: &[u8],
) -> HistoryEntry {
    let mut payload = format!(r#"{{"text":{}"#, go_json::encode_str(text));
    let fields = [
        ("reasoning_content", reasoning_content),
        ("reasoning_signature", reasoning_signature.trim()),
        (
            "reasoning_signature_source",
            reasoning_signature_source.trim(),
        ),
        ("reasoning_item_id", reasoning_item_id.trim()),
        ("reasoning_status", reasoning_status.trim()),
    ];
    for (name, value) in fields {
        if !value.is_empty() {
            payload.push_str(&format!(",\"{name}\":{}", go_json::encode_str(value)));
        }
    }
    if !reasoning_summary.is_empty()
        && let Ok(summary) = std::str::from_utf8(reasoning_summary)
    {
        payload.push_str(",\"reasoning_summary\":");
        payload.push_str(summary.trim());
    }
    payload.push('}');
    HistoryEntry {
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role: "assistant".into(),
        kind: "assistant_text".into(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// The note that tells the model the mode changed.
pub fn mode_change_entry(turn_seq: i64, request_id: &str, mode: AgentMode) -> HistoryEntry {
    let alias = mode_alias(mode).unwrap_or("agent");
    prompt_context_entry(
        turn_seq,
        request_id,
        "mode_change",
        "user",
        &wrap_system_reminder(&format!(
            "At this point, the active mode changed to {alias}; follow later mode reminders if present."
        )),
    )
}

fn action_entry(
    kind: &str,
    turn_seq: i64,
    request_id: &str,
    tool_call_id: &str,
    source: &str,
) -> HistoryEntry {
    metadata_entry(
        turn_seq,
        request_id,
        kind,
        &json!({"tool_call_id": tool_call_id.trim(), "source": source.trim()}),
    )
}

/// A shell was sent to the background.
pub fn background_shell_action_entry(
    turn_seq: i64,
    request_id: &str,
    tool_call_id: &str,
    source: &str,
) -> HistoryEntry {
    action_entry(
        "background_shell_action",
        turn_seq,
        request_id,
        tool_call_id,
        source,
    )
}

/// A subagent was sent to the background.
pub fn background_subagent_action_entry(
    turn_seq: i64,
    request_id: &str,
    tool_call_id: &str,
    source: &str,
) -> HistoryEntry {
    action_entry(
        "background_subagent_action",
        turn_seq,
        request_id,
        tool_call_id,
        source,
    )
}

/// A background task as the client reports it finished. The enum values are
/// given by name.
#[derive(Clone, Debug, Default)]
pub struct TaskCompletion<'a> {
    pub task_id: &'a str,
    pub kind: &'a str,
    pub status: &'a str,
    pub reason: &'a str,
    pub title: &'a str,
    pub detail: Option<&'a str>,
    pub output_path: Option<&'a str>,
    pub thread_id: Option<&'a str>,
}

/// One entry for each background task the client reported finished.
pub fn background_task_completion_entries(
    turn_seq: i64,
    request_id: &str,
    completions: &[Option<TaskCompletion<'_>>],
) -> Vec<HistoryEntry> {
    completions
        .iter()
        .flatten()
        .map(|completion| {
            let mut value = Map::new();
            value.insert("task_id".into(), completion.task_id.trim().into());
            value.insert("kind".into(), completion.kind.into());
            value.insert("status".into(), completion.status.into());
            value.insert("reason".into(), completion.reason.into());
            let optional = [
                ("title", Some(completion.title)),
                ("detail", completion.detail),
                ("output_path", completion.output_path),
                ("thread_id", completion.thread_id),
            ];
            for (key, text) in optional {
                let text = text.unwrap_or("").trim();
                if !text.is_empty() {
                    value.insert(key.into(), text.into());
                }
            }
            metadata_entry(
                turn_seq,
                request_id,
                "background_task_completion_action",
                &Value::Object(value),
            )
        })
        .collect()
}

/// What a tool call entry keeps of the call and the reasoning it was made
/// with (Go `newToolCallEntryWithProviderMetadata`); the payload keeps the
/// Go struct's field order.
#[allow(clippy::too_many_arguments)]
pub fn tool_call_entry(
    turn_seq: i64,
    request_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    reasoning_content: &str,
    reasoning_signature: &str,
    reasoning_signature_source: &str,
    reasoning_item_id: &str,
    reasoning_status: &str,
    reasoning_summary: &[u8],
    provider_item_id: &str,
    provider_call_id: &str,
    provider_status: &str,
    tool_call: &str,
) -> HistoryEntry {
    let mut payload = format!(
        r#"{{"tool_call_id":{},"tool_name":{}"#,
        go_json::encode_str(tool_call_id.trim()),
        go_json::encode_str(tool_name.trim())
    );
    payload.push_str(&reasoning_fields(
        reasoning_content,
        reasoning_signature,
        reasoning_signature_source,
        reasoning_item_id,
        reasoning_status,
        reasoning_summary,
    ));
    payload.push_str(&provider_fields(
        provider_item_id,
        provider_call_id,
        provider_status,
    ));
    // Go's field has no omitempty: a missing description is `null`.
    payload.push_str(",\"tool_call\":");
    payload.push_str(if tool_call.trim().is_empty() {
        "null"
    } else {
        tool_call.trim()
    });
    payload.push('}');
    HistoryEntry {
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role: "assistant".into(),
        kind: "tool_call".into(),
        tool_call_id: tool_call_id.trim().to_owned(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// The answer to a tool call, as the model reads it on the next pass (Go
/// `newToolResultEntry`). `tool_call` is the protojson of the finished call
/// the client described, empty when it gave none.
#[allow(clippy::too_many_arguments)]
pub fn tool_result_entry(
    turn_seq: i64,
    request_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &str,
    result_text: &str,
    reasoning_content: &str,
    tool_call: &str,
) -> HistoryEntry {
    let mut payload = format!(
        r#"{{"tool_call_id":{},"tool_name":{}"#,
        go_json::encode_str(tool_call_id.trim()),
        go_json::encode_str(tool_name.trim())
    );
    for (name, value) in [
        ("arguments", arguments.trim()),
        ("result_text", result_text.trim()),
        ("reasoning_content", reasoning_content.trim()),
    ] {
        if !value.is_empty() {
            payload.push_str(&format!(",\"{name}\":{}", go_json::encode_str(value)));
        }
    }
    if !tool_call.trim().is_empty() {
        payload.push_str(",\"tool_call\":");
        payload.push_str(tool_call.trim());
    }
    payload.push('}');
    HistoryEntry {
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role: "tool".into(),
        kind: "tool_result".into(),
        tool_call_id: tool_call_id.trim().to_owned(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// The reasoning fields the tool payloads share, in the Go struct's order,
/// each left out when empty (Go `omitempty`).
fn reasoning_fields(
    reasoning_content: &str,
    reasoning_signature: &str,
    reasoning_signature_source: &str,
    reasoning_item_id: &str,
    reasoning_status: &str,
    reasoning_summary: &[u8],
) -> String {
    let mut out = String::new();
    let fields = [
        ("reasoning_content", reasoning_content),
        ("reasoning_signature", reasoning_signature.trim()),
        (
            "reasoning_signature_source",
            reasoning_signature_source.trim(),
        ),
        ("reasoning_item_id", reasoning_item_id.trim()),
        ("reasoning_status", reasoning_status.trim()),
    ];
    for (name, value) in fields {
        if !value.is_empty() {
            out.push_str(&format!(",\"{name}\":{}", go_json::encode_str(value)));
        }
    }
    if !reasoning_summary.is_empty()
        && let Ok(summary) = std::str::from_utf8(reasoning_summary)
    {
        out.push_str(",\"reasoning_summary\":");
        out.push_str(summary.trim());
    }
    out
}

/// The provider item fields, in the Go struct's order.
fn provider_fields(
    provider_item_id: &str,
    provider_call_id: &str,
    provider_status: &str,
) -> String {
    let mut out = String::new();
    for (name, value) in [
        ("provider_item_id", provider_item_id.trim()),
        ("provider_call_id", provider_call_id.trim()),
        ("provider_status", provider_status.trim()),
    ] {
        if !value.is_empty() {
            out.push_str(&format!(",\"{name}\":{}", go_json::encode_str(value)));
        }
    }
    out
}
