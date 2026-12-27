//! The first entries a run writes into history (Go
//! `backend/forwarder/service_history_entries.go` `buildRunEntries` plus
//! the cursor-commands section of `agent/prompt/replay.go`).
//!
//! Order matters: the request context, the user message, the replay of
//! any selected cursor commands, the mode metadata, the run-request
//! metadata, and — when the client picked the mode itself — the note that
//! tells the model the mode changed.

use cursor_proto::agent::v1::{AgentMode, RequestContext, SelectedContext, UserMessage};

use crate::cancel::metadata_entry;
use crate::entries::{mode_change_entry, mode_entry, prompt_context_entry};
use crate::history::HistoryEntry;
use crate::prompt_guard::normalize_user_message_for_storage;
use crate::request_context::normalize_request_context_for_storage_mode;

/// What a run carries into its first entries.
pub struct RunInput<'a> {
    pub request_id: &'a str,
    pub user_message: Option<&'a UserMessage>,
    pub request_context: Option<&'a RequestContext>,
    pub mode: AgentMode,
    pub has_explicit_mode: bool,
    pub mode_source: &'a str,
    pub model_id: &'a str,
    pub model_name: &'a str,
    pub prewarm: bool,
}

/// Go `buildRunEntries`.
pub fn build_run_entries(input: &RunInput, turn_seq: i64) -> Result<Vec<HistoryEntry>, String> {
    let mut entries = Vec::with_capacity(4);
    if let Some(request_context) = input.request_context
        && let Some(normalized) =
            normalize_request_context_for_storage_mode(request_context, turn_seq == 1)
    {
        let payload = protojson_compact(&normalized)?;
        entries.push(HistoryEntry {
            turn_seq,
            request_id: input.request_id.trim().to_owned(),
            role: "user".into(),
            kind: "request_context".into(),
            payload: serde_json::value::RawValue::from_string(payload).ok(),
            ..HistoryEntry::default()
        });
    }
    if let Some(user_message) = input.user_message {
        let normalized = normalize_user_message_for_storage(user_message);
        let payload = protojson_compact(&normalized)?;
        entries.push(HistoryEntry {
            turn_seq,
            request_id: input.request_id.trim().to_owned(),
            role: "user".into(),
            kind: "user_message".into(),
            payload: serde_json::value::RawValue::from_string(payload).ok(),
            ..HistoryEntry::default()
        });
        if let Some((role, content)) = build_selected_cursor_commands_replay_message(&normalized) {
            entries.push(prompt_context_entry(
                turn_seq,
                input.request_id,
                "selected_cursor_commands",
                &role,
                &content,
            ));
        }
    }
    let mode = mode_entry(
        turn_seq,
        input.request_id,
        input.mode,
        input.has_explicit_mode,
        input.mode_source,
    )
    .ok_or_else(|| format!("mode {:?} has no alias", input.mode))?;
    entries.push(mode);
    entries.push(metadata_entry(
        turn_seq,
        input.request_id,
        "run_request",
        &serde_json::json!({
            "model_id": input.model_id,
            "model_name": input.model_name,
            "prewarm": input.prewarm,
        }),
    ));
    if input.has_explicit_mode {
        entries.push(mode_change_entry(turn_seq, input.request_id, input.mode));
    }
    Ok(entries)
}

/// protojson without the random whitespace Go inserts — the bytes differ
/// from Go's only in spacing, never in content.
fn protojson_compact<M: prost::Message + prost::Name>(message: &M) -> Result<String, String> {
    let value = cursor_proto::to_json(message).map_err(|error| error.to_string())?;
    serde_json::to_string(&value).map_err(|error| error.to_string())
}

/// The replay message the selected cursor commands of a user message
/// become (Go `BuildSelectedCursorCommandsReplayMessage`). Kept apart from
/// the user-message replay so old entries keep their model-visible meaning
/// across backend upgrades.
pub fn build_selected_cursor_commands_replay_message(
    user_message: &UserMessage,
) -> Option<(String, String)> {
    let content =
        build_selected_cursor_commands_prompt_section(user_message.selected_context.as_ref());
    if content.is_empty() {
        return None;
    }
    Some(("user".to_owned(), content))
}

/// `<cursor_commands>` with one `<cursor_command>` per command that has
/// content (Go `buildSelectedCursorCommandsPromptSection`).
pub fn build_selected_cursor_commands_prompt_section(
    selected_context: Option<&SelectedContext>,
) -> String {
    let Some(selected_context) = selected_context else {
        return String::new();
    };
    if selected_context.cursor_commands.is_empty() {
        return String::new();
    }
    let mut entries = Vec::new();
    for command in &selected_context.cursor_commands {
        let content = command.content.trim();
        if content.is_empty() {
            continue;
        }
        let name = command.name.trim();
        if name.is_empty() {
            entries.push(format!("<cursor_command>\n{content}\n</cursor_command>"));
        } else {
            entries.push(format!(
                "<cursor_command name=\"{}\">\n{content}\n</cursor_command>",
                escape_prompt_xml(name)
            ));
        }
    }
    if entries.is_empty() {
        return String::new();
    }
    format!(
        "<cursor_commands>\n{}\n</cursor_commands>",
        entries.join("\n\n")
    )
}

/// Go `escapePromptXML`: trimmed, then the four marks escaped in one pass.
pub fn escape_prompt_xml(value: &str) -> String {
    let trimmed = value.trim();
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}
