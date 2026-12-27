//! The messages a conversation's history replays as (Go
//! `HistoryProjector.ProjectPromptReplay`).

use std::collections::{HashMap, HashSet};

use cursor_proto::agent::v1 as agent;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::compaction_entries::{
    PRESERVED_TOOL_RESULT_LIMIT_BYTES, latest_completed_tool_call_id, preserved_indexes,
    rewrite_tool_result_entry,
};
use crate::history::transcript::{decode_proto, upgraded_tool_call};
use crate::history::{ConversationFile, HistoryEntry, without_canceled_turns};
use crate::model::types::{Message, ToolCall, ToolFunction};
use crate::prompt::{
    request_context_messages, tool_call_descriptor, tool_call_messages, tool_result_message,
    user_message,
};
use crate::tool_result_replay::limit_result;

const OPENAI_RESPONSES: &str = "openai_responses";

fn raw_present<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Box<RawValue>>, D::Error> {
    Box::<RawValue>::deserialize(input).map(Some)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ModelMessagePayload {
    message: Option<Message>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PromptContextPayload {
    source: String,
    role: String,
    content: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SummaryPayload {
    summary: String,
    current_turn_seq: i64,
    current_request_id: String,
    preserve_current_turn_inputs: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AssistantTextPayload {
    text: String,
    reasoning_content: String,
    reasoning_signature: String,
    reasoning_signature_source: String,
    reasoning_item_id: String,
    reasoning_status: String,
    reasoning_summary: Value,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ToolPayload {
    tool_call_id: String,
    tool_name: String,
    arguments: String,
    result_text: String,
    reasoning_content: String,
    reasoning_signature: String,
    reasoning_signature_source: String,
    reasoning_item_id: String,
    reasoning_status: String,
    reasoning_summary: Value,
    provider_item_id: String,
    provider_call_id: String,
    provider_status: String,
    #[serde(deserialize_with = "raw_present")]
    tool_call: Option<Box<RawValue>>,
}

/// A payload as Go's `json.Unmarshal` reads it into a struct.
fn payload_of<T: Default + for<'de> Deserialize<'de>>(entry: &HistoryEntry) -> Result<T, String> {
    let text = payload_text(entry).trim();
    if text.is_empty() {
        return Err("unexpected end of JSON input".into());
    }
    if text == "null" {
        return Ok(T::default());
    }
    if !text.starts_with('{') {
        return Err("expected an object".into());
    }
    serde_json::from_str(text).map_err(|error| error.to_string())
}

fn payload_text(entry: &HistoryEntry) -> &str {
    entry.payload.as_ref().map_or("", |payload| payload.get())
}

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Whether reasoning is worth sending back to the model.
pub fn has_replayable_reasoning(content: &str, signature: &str, source: &str) -> bool {
    !content.trim().is_empty()
        || (!signature.trim().is_empty() && source.trim() == OPENAI_RESPONSES)
}

fn is_summary_kind(kind: &str) -> bool {
    matches!(kind.trim(), "compaction_summary" | "compacted_summary")
}

fn is_replay_kind(kind: &str) -> bool {
    matches!(
        kind.trim(),
        "model_message"
            | "compaction_summary"
            | "compacted_summary"
            | "user_message"
            | "request_context"
            | "prompt_context"
            | "assistant_text"
            | "tool_call"
            | "tool_result"
    )
}

/// The entries after the latest compaction, with what the summary replaced
/// dropped and older tool results cut down.
fn compacted_entries(entries: &[HistoryEntry]) -> Vec<HistoryEntry> {
    let Some(compaction) = entries
        .iter()
        .rposition(|entry| is_summary_kind(&entry.kind))
    else {
        return entries.to_vec();
    };
    let payload: SummaryPayload = payload_of(&entries[compaction]).unwrap_or_default();
    let preserved: HashSet<usize> = if payload.preserve_current_turn_inputs {
        let latest = latest_completed_tool_call_id(
            entries,
            payload.current_turn_seq,
            &payload.current_request_id,
        );
        preserved_indexes(
            entries,
            payload.current_turn_seq,
            &payload.current_request_id,
            &latest,
        )
    } else {
        HashSet::new()
    };
    let mut kept = Vec::with_capacity(entries.len() - compaction);
    for (index, entry) in entries.iter().enumerate() {
        if index < compaction && is_replay_kind(&entry.kind) && !preserved.contains(&index) {
            continue;
        }
        let mut entry = entry.clone();
        if index < compaction
            && let Some(rewritten) =
                rewrite_tool_result_entry(&entry, PRESERVED_TOOL_RESULT_LIMIT_BYTES, false)
        {
            entry = rewritten;
        }
        kept.push(entry);
    }
    kept
}

/// The tool a call is, by the message it holds.
pub fn infer_tool_name(call: &agent::ToolCall) -> &'static str {
    use agent::tool_call::Tool;
    match &call.tool {
        Some(Tool::ReadToolCall(_)) => "Read",
        Some(Tool::UpdateTodosToolCall(_)) => "TodoWrite",
        Some(Tool::ReadTodosToolCall(_)) => "ReadTodos",
        Some(Tool::DeleteToolCall(_)) => "Delete",
        Some(Tool::GrepToolCall(_)) => "Grep",
        Some(Tool::GlobToolCall(_)) => "Glob",
        Some(Tool::ShellToolCall(_)) => "Shell",
        Some(Tool::AwaitToolCall(_)) => "AwaitShell",
        Some(Tool::WriteShellStdinToolCall(_)) => "WriteShellStdin",
        Some(Tool::EditToolCall(edit)) => {
            use agent::edit_result::Result as Edit;
            let structured = matches!(
                edit.result.as_ref().and_then(|result| result.result.as_ref()),
                Some(Edit::Success(success))
                    if success.before_full_file_content.is_some() || success.diff_string.is_some()
            );
            let writes = edit
                .args
                .as_ref()
                .is_some_and(|args| args.stream_content.is_some());
            if structured || !writes {
                "Edit"
            } else {
                "Write"
            }
        }
        Some(Tool::LsToolCall(_)) => "Ls",
        Some(Tool::McpToolCall(_)) => "CallMcpTool",
        Some(Tool::ListMcpResourcesToolCall(_)) => "ListMcpResources",
        Some(Tool::ReadMcpResourceToolCall(_)) => "FetchMcpResource",
        Some(Tool::CreatePlanToolCall(_)) => "CreatePlan",
        Some(Tool::AskQuestionToolCall(_)) => "AskQuestion",
        Some(Tool::WebSearchToolCall(_)) => "WebSearch",
        Some(Tool::WebFetchToolCall(_)) => "WebFetch",
        Some(Tool::SwitchModeToolCall(_)) => "SwitchMode",
        Some(Tool::GenerateImageToolCall(_)) => "GenerateImage",
        Some(Tool::TaskToolCall(_)) => "Task",
        _ => "",
    }
}

fn is_legacy_patch_edit(name: &str) -> bool {
    matches!(name.trim(), "PatchEditLines" | "PatchEditSpan")
}

fn effective_tool_name(current: &str, over: &str) -> String {
    if is_legacy_patch_edit(current) || is_legacy_patch_edit(over) {
        return "Edit".into();
    }
    match current.trim() {
        "PatchEdit" | "Edit" | "Write" => match over.trim() {
            "PatchEdit" => "PatchEdit".into(),
            "Edit" => "Edit".into(),
            "Write" => "Write".into(),
            _ => current.trim().to_owned(),
        },
        _ => over.trim().to_owned(),
    }
}

fn override_replay(message: &mut Message, tool_name: &str, arguments: &str) {
    let over_name = tool_name.trim();
    let over_args = arguments.trim();
    if over_name.is_empty() {
        return;
    }
    match message.role.trim() {
        "assistant" => {
            for call in &mut message.tool_calls {
                let name = effective_tool_name(&call.function.name, over_name);
                let mut args = first_non_empty(&[over_args, &call.function.arguments, "{}"]);
                if is_legacy_patch_edit(over_name) {
                    args = first_non_empty(&[&call.function.arguments, "{}"]);
                }
                call.function.name = name;
                call.function.arguments = first_non_empty(&[&args, "{}"]);
            }
        }
        "tool" => message.name = effective_tool_name(message.name.trim(), over_name),
        _ => {}
    }
}

fn carry_reasoning(message: &mut Message, payload: &ToolPayload) {
    message.reasoning_content = payload.reasoning_content.clone();
    message.reasoning_signature = payload.reasoning_signature.clone();
    message.reasoning_signature_source = payload.reasoning_signature_source.clone();
    message.openai_responses_reasoning_id = payload.reasoning_item_id.clone();
    message.openai_responses_reasoning_status = payload.reasoning_status.clone();
    message.openai_responses_reasoning_summary = payload.reasoning_summary.clone();
    if let Some(first) = message.tool_calls.first_mut() {
        first.openai_responses_id = payload.provider_item_id.trim().to_owned();
        first.openai_responses_call_id = payload.provider_call_id.trim().to_owned();
        first.openai_responses_status = payload.provider_status.trim().to_owned();
    }
}

fn raw_text(raw: &Option<Box<RawValue>>) -> &str {
    raw.as_ref().map_or("", |raw| raw.get())
}

/// The messages `conversation` replays as. `today` is the date the request
/// context tells the model, written like `Monday Jan 2, 2006`.
pub fn project_prompt_replay(
    conversation: &ConversationFile,
    today: &str,
) -> Result<Vec<Message>, String> {
    let compacted = compacted_entries(&conversation.entries);
    let entries = without_canceled_turns(&compacted);
    let current_turn = conversation.next_turn_seq - 1;
    let mut messages: Vec<Message> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut open: HashSet<String> = HashSet::new();
    let mut call_index: HashMap<String, usize> = HashMap::new();
    for entry in entries.iter() {
        match entry.kind.trim() {
            "model_message" => {
                let payload: ModelMessagePayload = payload_of(entry)
                    .map_err(|error| format!("decode model_message entry: {error}"))?;
                if let Some(message) = payload.message
                    && !message.role.trim().is_empty()
                {
                    messages.push(message);
                }
            }
            "compaction_summary" | "compacted_summary" | "context_projection_summary" => {
                if let Ok(payload) = payload_of::<SummaryPayload>(entry) {
                    let summary = payload.summary.trim();
                    if !summary.is_empty() {
                        messages.push(plain(
                            "user",
                            format!("<conversation_summary>\n{summary}\n</conversation_summary>"),
                        ));
                    }
                }
            }
            "user_message" => {
                let sent: agent::UserMessage = decode_proto(payload_text(entry))
                    .map_err(|error| format!("decode user_message entry: {error}"))?;
                messages.extend(user_message(&sent));
            }
            "request_context" => {
                let context: agent::RequestContext = decode_proto(payload_text(entry))
                    .map_err(|error| format!("decode request_context entry: {error}"))?;
                messages.extend(request_context_messages(&context, today));
            }
            "prompt_context" => {
                let payload: PromptContextPayload = payload_of(entry)
                    .map_err(|error| format!("decode prompt_context entry: {error}"))?;
                let role = first_non_empty(&[&payload.role, "user"]);
                let content = payload.content.trim();
                if !payload.source.trim().is_empty()
                    && !content.is_empty()
                    && matches!(role.as_str(), "user" | "system")
                {
                    messages.push(plain(&role, content.to_owned()));
                }
            }
            "assistant_text" => {
                let payload: AssistantTextPayload = payload_of(entry)
                    .map_err(|error| format!("decode assistant_text entry: {error}"))?;
                let text = payload.text.trim();
                if text.is_empty()
                    && !payload.reasoning_content.trim().is_empty()
                    && !open.is_empty()
                {
                    continue;
                }
                if text.is_empty()
                    && !has_replayable_reasoning(
                        &payload.reasoning_content,
                        &payload.reasoning_signature,
                        &payload.reasoning_signature_source,
                    )
                {
                    continue;
                }
                messages.push(Message {
                    role: "assistant".into(),
                    content: text.to_owned(),
                    reasoning_content: payload.reasoning_content,
                    reasoning_signature: payload.reasoning_signature,
                    reasoning_signature_source: payload.reasoning_signature_source,
                    openai_responses_reasoning_id: payload.reasoning_item_id,
                    openai_responses_reasoning_status: payload.reasoning_status,
                    openai_responses_reasoning_summary: payload.reasoning_summary,
                    ..Message::default()
                });
            }
            "tool_call" => {
                let payload: ToolPayload = payload_of(entry)
                    .map_err(|error| format!("decode tool_call entry: {error}"))?;
                let call = upgraded_tool_call(raw_text(&payload.tool_call))
                    .map_err(|error| format!("decode tool_call payload: {error}"))?;
                let Some(mut replay) = tool_call_descriptor(&payload.tool_call_id, &call) else {
                    continue;
                };
                carry_reasoning(&mut replay, &payload);
                messages.push(replay);
                let id = payload.tool_call_id.trim();
                if !id.is_empty() {
                    call_index.insert(id.to_owned(), messages.len() - 1);
                    seen.insert(id.to_owned());
                    open.insert(id.to_owned());
                }
            }
            "tool_result" => {
                let payload: ToolPayload = payload_of(entry)
                    .map_err(|error| format!("decode tool_result entry: {error}"))?;
                let historical =
                    entry.turn_seq > 0 && current_turn > 0 && entry.turn_seq < current_turn;
                let mut state = State {
                    messages: &mut messages,
                    seen: &mut seen,
                    open: &mut open,
                    call_index: &mut call_index,
                };
                project_tool_result(&mut state, &payload, historical)?;
            }
            _ => {}
        }
    }
    Ok(normalize_sequence(messages))
}

fn plain(role: &str, content: String) -> Message {
    Message {
        role: role.into(),
        content,
        ..Message::default()
    }
}

struct State<'a> {
    messages: &'a mut Vec<Message>,
    seen: &'a mut HashSet<String>,
    open: &'a mut HashSet<String>,
    call_index: &'a mut HashMap<String, usize>,
}

fn project_tool_result(
    state: &mut State,
    payload: &ToolPayload,
    historical: bool,
) -> Result<(), String> {
    let id = payload.tool_call_id.trim();
    let has_call = payload.tool_call.is_some();
    if state.seen.contains(id) {
        state.open.remove(id);
        if let Some(index) = state.call_index.remove(id)
            && index < state.messages.len()
        {
            override_replay(
                &mut state.messages[index],
                &payload.tool_name,
                &payload.arguments,
            );
        }
        let call = has_call
            .then(|| upgraded_tool_call(raw_text(&payload.tool_call)).ok())
            .flatten();
        let mut name = payload.tool_name.trim().to_owned();
        if name.is_empty()
            && let Some(call) = &call
        {
            name = infer_tool_name(call).to_owned();
        }
        if id.is_empty() || name.is_empty() {
            return Ok(());
        }
        if !has_call && name == "Write" {
            return Ok(());
        }
        if let Some(call) = &call
            && let Some(mut replay) = tool_result_message(id, call)
        {
            replay.name = name.clone();
            replay.content = limit_result(
                &name,
                &replay.content,
                &payload.result_text,
                true,
                historical,
            );
            state.messages.push(replay);
            return Ok(());
        }
        state.messages.push(Message {
            role: "tool".into(),
            name: name.clone(),
            tool_call_id: id.to_owned(),
            content: limit_result(&name, &payload.result_text, "", false, historical),
            ..Message::default()
        });
        return Ok(());
    }
    if has_call {
        let call = upgraded_tool_call(raw_text(&payload.tool_call))
            .map_err(|error| format!("decode tool_result tool_call entry: {error}"))?;
        let Some(mut pair) = tool_call_messages(&payload.tool_call_id, &call) else {
            return Ok(());
        };
        for message in &mut pair {
            override_replay(message, &payload.tool_name, &payload.arguments);
        }
        for message in &mut pair {
            if message.role.trim() == "assistant" && !message.tool_calls.is_empty() {
                carry_reasoning(message, payload);
            }
        }
        for mut replay in pair {
            if replay.role.trim() == "tool" {
                let name = first_non_empty(&[&replay.name, &payload.tool_name]);
                replay.content = limit_result(
                    &name,
                    &replay.content,
                    &payload.result_text,
                    true,
                    historical,
                );
            }
            state.messages.push(replay);
        }
        return Ok(());
    }
    if id.is_empty() || payload.tool_name.trim().is_empty() {
        return Ok(());
    }
    if payload.tool_name.trim() == "Write" {
        return Ok(());
    }
    if !has_replayable_reasoning(
        &payload.reasoning_content,
        &payload.reasoning_signature,
        &payload.reasoning_signature_source,
    ) {
        return Ok(());
    }
    let name = effective_tool_name(payload.tool_name.trim(), payload.tool_name.trim());
    let mut arguments = first_non_empty(&[&payload.arguments, "{}"]);
    if is_legacy_patch_edit(&payload.tool_name) {
        arguments = "{}".into();
    }
    let mut call_message = Message {
        role: "assistant".into(),
        tool_calls: vec![ToolCall {
            id: id.to_owned(),
            call_type: "function".into(),
            openai_responses_id: payload.provider_item_id.trim().to_owned(),
            openai_responses_call_id: payload.provider_call_id.trim().to_owned(),
            openai_responses_status: payload.provider_status.trim().to_owned(),
            function: ToolFunction {
                name: name.clone(),
                arguments,
            },
            ..ToolCall::default()
        }],
        ..Message::default()
    };
    call_message.reasoning_content = payload.reasoning_content.clone();
    call_message.reasoning_signature = payload.reasoning_signature.clone();
    call_message.reasoning_signature_source = payload.reasoning_signature_source.clone();
    call_message.openai_responses_reasoning_id = payload.reasoning_item_id.clone();
    call_message.openai_responses_reasoning_status = payload.reasoning_status.clone();
    call_message.openai_responses_reasoning_summary = payload.reasoning_summary.clone();
    state.messages.push(call_message);
    state.messages.push(Message {
        role: "tool".into(),
        name,
        tool_call_id: id.to_owned(),
        content: limit_result(
            &payload.tool_name,
            &payload.result_text,
            "",
            false,
            historical,
        ),
        ..Message::default()
    });
    Ok(())
}

// ----------------------------------------------------------- normalizing

fn normalize_sequence(messages: Vec<Message>) -> Vec<Message> {
    crate::replay_normalize::normalize_replay_message_sequence(&messages)
}
