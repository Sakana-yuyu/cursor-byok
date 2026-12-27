//! The checkpoint state and blobs projected from a stored history (Go
//! `backend/forwarder/projector.go` `ProjectCheckpointProjection`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use base64::Engine as _;
use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::compaction_entries::conversation_summary_bytes;
use crate::history::transcript::{decode_proto, upgraded_tool_call};
use crate::history::{ConversationFile, HistoryEntry, without_canceled_turns};
use crate::model::go_json;
use crate::model::types::Message;
use crate::replay_projection::{has_replayable_reasoning, project_prompt_replay};

const AGENT_ARTIFACTS_BLOB_PREFIX: &str = "artifacts/canvases/";

/// One content-addressed blob the checkpoint refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointBlob {
    pub id: Vec<u8>,
    pub data: Vec<u8>,
}

/// The checkpoint state and every blob it references, in insertion order.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointProjection {
    pub state: agent::ConversationStateStructure,
    pub blobs: Vec<CheckpointBlob>,
}

#[derive(Default)]
struct BlobGraph {
    blobs: Vec<CheckpointBlob>,
    known: HashSet<Vec<u8>>,
}

impl BlobGraph {
    fn add(&mut self, data: Vec<u8>) -> Vec<u8> {
        let id = Sha256::digest(&data).to_vec();
        if self.known.insert(id.clone()) {
            self.blobs.push(CheckpointBlob {
                id: id.clone(),
                data,
            });
        }
        id
    }
}

fn payload_text(entry: &HistoryEntry) -> &str {
    entry.payload.as_ref().map_or("", |payload| payload.get())
}

fn payload_of<T: Default + for<'de> Deserialize<'de>>(entry: &HistoryEntry) -> Result<T, String> {
    let text = payload_text(entry).trim();
    if text.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(text).map_err(|error| error.to_string())
}

use crate::entries::parse_mode_alias;

fn raw_present<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Box<RawValue>>, D::Error> {
    Box::<RawValue>::deserialize(input).map(Some)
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

#[derive(Deserialize, Default)]
#[serde(default)]
struct SummaryPayload {
    summary: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PlanJson {
    id: String,
    path: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TodoJson {
    id: String,
    content: String,
    status: i32,
    #[serde(alias = "createdAt")]
    created_at: i64,
    #[serde(alias = "updatedAt")]
    updated_at: i64,
    dependencies: Vec<String>,
}

impl From<TodoJson> for agent::TodoItem {
    fn from(item: TodoJson) -> Self {
        Self {
            id: item.id,
            content: item.content,
            status: item.status,
            created_at: item.created_at,
            updated_at: item.updated_at,
            dependencies: item.dependencies,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RuntimeStatePayload {
    plan_text: String,
    plans: HashMap<String, PlanJson>,
    todos: Vec<TodoJson>,
}

#[derive(Default)]
struct StructuredState {
    plan_text: String,
    has_plan: bool,
    plans: HashMap<String, agent::PlanRegistryEntry>,
    todos: Vec<agent::TodoItem>,
    has_todos: bool,
}

fn clone_plans(
    items: &HashMap<String, agent::PlanRegistryEntry>,
) -> HashMap<String, agent::PlanRegistryEntry> {
    items
        .iter()
        .filter_map(|(key, item)| {
            let key = key.trim();
            (!key.is_empty()).then(|| {
                let mut item = item.clone();
                item.id = item.id.trim().to_owned();
                item.path = item.path.trim().to_owned();
                if item.id.is_empty() {
                    item.id = key.to_owned();
                }
                (key.to_owned(), item)
            })
        })
        .collect()
}

fn upsert_current_plan(
    plans: &HashMap<String, agent::PlanRegistryEntry>,
    plan_uri: &str,
) -> HashMap<String, agent::PlanRegistryEntry> {
    let uri = plan_uri.trim();
    if uri.is_empty() {
        return clone_plans(plans);
    }
    let mut next = clone_plans(plans);
    let mut key = "current".to_owned();
    if !next.contains_key(&key) && next.len() == 1 {
        key = next.keys().next().cloned().unwrap_or(key);
    }
    next.insert(
        key.clone(),
        agent::PlanRegistryEntry {
            id: key,
            path: uri.to_owned(),
        },
    );
    next
}

fn timestamp_millis(entry: &HistoryEntry) -> i64 {
    let at = entry.created_at.0;
    let millis = at.unix_timestamp().saturating_mul(1000) + i64::from(at.nanosecond() / 1_000_000);
    if millis == 0 { 1 } else { millis }
}

fn normalize_todos(
    items: &[agent::TodoItem],
    now: i64,
    validate: bool,
) -> Result<Vec<agent::TodoItem>, String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let mut next = item.clone();
        next.id = next.id.trim().to_owned();
        next.content = next.content.trim().to_owned();
        if validate {
            if next.id.is_empty() {
                return Err("todo id is required".into());
            }
            if next.content.is_empty() {
                return Err("todo content is required".into());
            }
        }
        if next.status == 0 {
            next.status = i32::from(agent::TodoStatus::Pending);
        }
        if next.created_at <= 0 {
            next.created_at = now;
        }
        if next.updated_at <= 0 {
            next.updated_at = next.created_at;
        }
        out.push(next);
    }
    Ok(out)
}

fn merge_todos(
    existing: &[agent::TodoItem],
    updates: &[agent::TodoItem],
    now: i64,
) -> Result<Vec<agent::TodoItem>, String> {
    let mut result = normalize_todos(existing, now, false)?;
    let mut by_id: HashMap<String, usize> = result
        .iter()
        .enumerate()
        .map(|(index, item)| (item.id.trim().to_owned(), index))
        .collect();
    for update in updates {
        let id = update.id.trim();
        if id.is_empty() {
            return Err("todo id is required".into());
        }
        let content = update.content.trim();
        if let Some(&index) = by_id.get(id) {
            let next = &mut result[index];
            if !content.is_empty() {
                next.content = content.to_owned();
            }
            if update.status != 0 {
                next.status = update.status;
            }
            next.updated_at = now;
            if !update.dependencies.is_empty() {
                next.dependencies = update.dependencies.clone();
            }
        } else {
            let mut next = update.clone();
            next.id = id.to_owned();
            next.content = content.to_owned();
            if next.status == 0 {
                next.status = i32::from(agent::TodoStatus::Pending);
            }
            if next.created_at <= 0 {
                next.created_at = now;
            }
            if next.updated_at <= 0 {
                next.updated_at = next.created_at;
            }
            by_id.insert(id.to_owned(), result.len());
            result.push(next);
        }
    }
    Ok(result)
}

fn flatten_create_plan_todos(args: Option<&agent::CreatePlanArgs>) -> Vec<agent::TodoItem> {
    let Some(args) = args else { return Vec::new() };
    if !args.todos.is_empty() {
        return args.todos.clone();
    }
    args.phases
        .iter()
        .flat_map(|phase| phase.todos.clone())
        .collect()
}

fn project_structured_state(conversation: &ConversationFile) -> Result<StructuredState, String> {
    let mut state = StructuredState::default();
    let entries = without_canceled_turns(&conversation.entries);
    for entry in entries.as_ref() {
        match entry.kind.trim() {
            "runtime_state" => {
                let payload: RuntimeStatePayload = payload_of(entry)
                    .map_err(|error| format!("decode runtime_state entry: {error}"))?;
                if !payload.plan_text.trim().is_empty() {
                    state.plan_text = payload.plan_text.trim().to_owned();
                    state.has_plan = true;
                }
                if !payload.plans.is_empty() {
                    state.plans = payload
                        .plans
                        .into_iter()
                        .filter_map(|(key, item)| {
                            let key = key.trim();
                            (!key.is_empty()).then(|| {
                                let id = {
                                    let id = item.id.trim();
                                    if id.is_empty() {
                                        key.to_owned()
                                    } else {
                                        id.to_owned()
                                    }
                                };
                                (
                                    key.to_owned(),
                                    agent::PlanRegistryEntry {
                                        id,
                                        path: item.path.trim().to_owned(),
                                    },
                                )
                            })
                        })
                        .collect();
                }
                if !payload.todos.is_empty() {
                    state.todos = payload
                        .todos
                        .into_iter()
                        .map(agent::TodoItem::from)
                        .collect();
                    state.has_todos = true;
                }
            }
            "tool_result" => {
                let payload: ToolPayload = payload_of(entry)
                    .map_err(|error| format!("decode structured state tool_result: {error}"))?;
                let Some(raw) = payload.tool_call else {
                    continue;
                };
                let tool_call = upgraded_tool_call(raw.get())
                    .map_err(|error| format!("decode structured state tool_call: {error}"))?;
                let entry_time = timestamp_millis(entry);
                match tool_call.tool {
                    Some(agent::tool_call::Tool::CreatePlanToolCall(call)) => {
                        let success = call
                            .result
                            .as_ref()
                            .and_then(|result| result.result.as_ref())
                            .is_some_and(|result| {
                                matches!(result, agent::create_plan_result::Result::Success(_))
                            });
                        if !success {
                            continue;
                        }
                        let plan_uri = call
                            .result
                            .as_ref()
                            .map(|result| result.plan_uri.trim().to_owned())
                            .unwrap_or_default();
                        if plan_uri.is_empty() {
                            continue;
                        }
                        let args = call.args;
                        state.plan_text = args
                            .as_ref()
                            .map(|args| args.plan.trim().to_owned())
                            .unwrap_or_default();
                        state.has_plan = true;
                        state.plans = upsert_current_plan(&state.plans, &plan_uri);
                        state.todos = normalize_todos(
                            &flatten_create_plan_todos(args.as_ref()),
                            entry_time,
                            false,
                        )?;
                        state.has_todos = true;
                    }
                    Some(agent::tool_call::Tool::UpdateTodosToolCall(call)) => {
                        let Some(success) = call
                            .result
                            .as_ref()
                            .and_then(|result| result.result.as_ref())
                            .and_then(|result| match result {
                                agent::update_todos_result::Result::Success(success) => {
                                    Some(success)
                                }
                                _ => None,
                            })
                        else {
                            continue;
                        };
                        let mut todos = normalize_todos(&success.todos, entry_time, false)?;
                        if !success.was_merge
                            && !crate::todo_update::missing_active_ids(&state.todos, &todos)
                                .is_empty()
                        {
                            todos = merge_todos(&state.todos, &todos, entry_time)?;
                        }
                        state.todos = todos;
                        state.has_todos = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(state)
}

fn json_object(fields: Vec<(&str, String)>) -> String {
    let fields = fields
        .into_iter()
        .map(|(key, value)| format!("{}:{value}", go_json::encode_str(key)))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{fields}}}")
}

fn content_part_json(part: &crate::model::types::ContentPart) -> String {
    let mut fields = vec![("type", go_json::encode_str(&part.part_type))];
    if !part.text.is_empty() {
        fields.push(("text", go_json::encode_str(&part.text)));
    }
    if let Some(image) = &part.image {
        let mut image_fields = Vec::new();
        if !image.mime_type.is_empty() {
            image_fields.push(("mime_type", go_json::encode_str(&image.mime_type)));
        }
        if !image.path.is_empty() {
            image_fields.push(("path", go_json::encode_str(&image.path)));
        }
        if !image.data.is_empty() {
            image_fields.push((
                "data",
                go_json::encode_str(&base64::engine::general_purpose::STANDARD.encode(&image.data)),
            ));
        }
        fields.push(("image", json_object(image_fields)));
    }
    json_object(fields)
}

fn replay_tool_call_json(call: &crate::model::types::ToolCall) -> String {
    let mut fields = vec![("id", go_json::encode_str(&call.id))];
    if call.index != 0 {
        fields.push(("index", call.index.to_string()));
    }
    fields.push(("type", go_json::encode_str(&call.call_type)));
    let function = json_object(vec![
        ("name", go_json::encode_str(&call.function.name)),
        ("arguments", go_json::encode_str(&call.function.arguments)),
    ]);
    fields.push(("function", function));
    if !call.openai_responses_id.is_empty() {
        fields.push((
            "openai_responses_id",
            go_json::encode_str(&call.openai_responses_id),
        ));
    }
    if !call.openai_responses_call_id.is_empty() {
        fields.push((
            "openai_responses_call_id",
            go_json::encode_str(&call.openai_responses_call_id),
        ));
    }
    if !call.openai_responses_status.is_empty() {
        fields.push((
            "openai_responses_status",
            go_json::encode_str(&call.openai_responses_status),
        ));
    }
    json_object(fields)
}

fn replay_message_json(message: &Message) -> Vec<u8> {
    let mut fields = vec![("content", go_json::encode_str(&message.content))];
    if !message.content_parts.is_empty() {
        let parts = message
            .content_parts
            .iter()
            .map(content_part_json)
            .collect::<Vec<_>>()
            .join(",");
        fields.push(("content_parts", format!("[{parts}]")));
    }
    if !message.name.trim().is_empty() {
        fields.push(("name", go_json::encode_str(&message.name)));
    }
    if !message.openai_responses_reasoning_id.trim().is_empty() {
        fields.push((
            "openai_responses_reasoning_id",
            go_json::encode_str(message.openai_responses_reasoning_id.trim()),
        ));
    }
    if !message.openai_responses_reasoning_status.trim().is_empty() {
        fields.push((
            "openai_responses_reasoning_status",
            go_json::encode_str(message.openai_responses_reasoning_status.trim()),
        ));
    }
    if !message.openai_responses_reasoning_summary.is_null() {
        fields.push((
            "openai_responses_reasoning_summary",
            go_json::encode(&message.openai_responses_reasoning_summary),
        ));
    }
    if !message.reasoning_content.trim().is_empty()
        || (message.role.trim() == "assistant" && !message.tool_calls.is_empty())
    {
        fields.push((
            "reasoning_content",
            go_json::encode_str(&message.reasoning_content),
        ));
    }
    if !message.reasoning_signature.trim().is_empty() {
        fields.push((
            "reasoning_signature",
            go_json::encode_str(&message.reasoning_signature),
        ));
    }
    if !message.reasoning_signature_source.trim().is_empty() {
        fields.push((
            "reasoning_signature_source",
            go_json::encode_str(message.reasoning_signature_source.trim()),
        ));
    }
    fields.push(("role", go_json::encode_str(&message.role)));
    if !message.tool_call_id.trim().is_empty() {
        fields.push(("tool_call_id", go_json::encode_str(&message.tool_call_id)));
    }
    if !message.tool_calls.is_empty() {
        let calls = message
            .tool_calls
            .iter()
            .map(replay_tool_call_json)
            .collect::<Vec<_>>()
            .join(",");
        fields.push(("tool_calls", format!("[{calls}]")));
    }
    fields.sort_by_key(|(left, _)| *left);
    json_object(fields).into_bytes()
}

fn markdown_link_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r#"(!?\[[^\]\r\n]*\])\((?:<([^>\r\n]+)>|([^\s)\r\n]+))((?:\s+(?:\"[^\"\r\n]*\"|'[^'\r\n]*'|\([^\)\r\n]*\)))?)\)"#)
            .expect("managed canvas markdown link pattern")
    })
}

fn managed_canvas_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)(?:^|/)\.cursor/projects/[^/]+/canvases/([^/]+)\.canvas\.tsx$")
            .expect("managed canvas path pattern")
    })
}

fn artifact_bundle_path_alias(file_name: &str) -> String {
    let file_name = file_name.trim();
    if file_name.is_empty() {
        return String::new();
    }
    format!("{AGENT_ARTIFACTS_BLOB_PREFIX}{file_name}.canvas.bundle.gz")
}

fn rewrite_managed_canvas_links(text: &str) -> String {
    if text.trim().is_empty() {
        return text.to_owned();
    }
    markdown_link_pattern()
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let original = captures.get(0).map_or("", |part| part.as_str());
            let label = captures.get(1).map_or("", |part| part.as_str());
            if label.starts_with('!') {
                return original.to_owned();
            }
            let angle_target = captures.get(2).map(|part| part.as_str());
            let bare_target = captures.get(3).map(|part| part.as_str());
            let Some(target) = angle_target.or(bare_target) else {
                return original.to_owned();
            };
            let normalized = target.replace('\\', "/");
            let Some(managed) = managed_canvas_pattern().captures(&normalized) else {
                return original.to_owned();
            };
            let file_name = managed.get(1).map_or("", |part| part.as_str());
            let alias = artifact_bundle_path_alias(file_name);
            if alias.is_empty() {
                return original.to_owned();
            }
            let suffix = captures.get(4).map_or("", |part| part.as_str());
            let angle_wrapped = angle_target.is_some() || alias.contains([' ', '\t']);
            let target = if angle_wrapped {
                format!("<{alias}>")
            } else {
                alias
            };
            format!("{label}({target}{suffix})")
        })
        .into_owned()
}

fn thinking_step(payload_text: &str) -> agent::ConversationStep {
    agent::ConversationStep {
        message: Some(agent::conversation_step::Message::ThinkingMessage(
            agent::ThinkingMessage {
                text: payload_text.to_owned(),
                ..Default::default()
            },
        )),
    }
}

fn assistant_step(text: &str) -> agent::ConversationStep {
    agent::ConversationStep {
        message: Some(agent::conversation_step::Message::AssistantMessage(
            agent::AssistantMessage {
                text: text.to_owned(),
                ..Default::default()
            },
        )),
    }
}

fn tool_step(tool_call: agent::ToolCall) -> agent::ConversationStep {
    agent::ConversationStep {
        message: Some(agent::conversation_step::Message::ToolCall(tool_call)),
    }
}

fn should_persist_tool_result_name(tool_name: &str) -> bool {
    matches!(
        tool_name.trim(),
        "PatchEdit" | "PatchEditLines" | "PatchEditSpan" | "Edit" | "Write" | "GenerateImage"
    )
}

fn infer_tool_name(tool_call: &agent::ToolCall) -> String {
    match tool_call.tool.as_ref() {
        Some(agent::tool_call::Tool::ReadToolCall(_)) => "Read",
        Some(agent::tool_call::Tool::UpdateTodosToolCall(_)) => "TodoWrite",
        Some(agent::tool_call::Tool::ReadTodosToolCall(_)) => "ReadTodos",
        Some(agent::tool_call::Tool::DeleteToolCall(_)) => "Delete",
        Some(agent::tool_call::Tool::GrepToolCall(_)) => "Grep",
        Some(agent::tool_call::Tool::GlobToolCall(_)) => "Glob",
        Some(agent::tool_call::Tool::ShellToolCall(_)) => "Shell",
        Some(agent::tool_call::Tool::AwaitToolCall(_)) => "AwaitShell",
        Some(agent::tool_call::Tool::WriteShellStdinToolCall(_)) => "WriteShellStdin",
        Some(agent::tool_call::Tool::EditToolCall(call)) => {
            let structured = call
                .result
                .as_ref()
                .and_then(|result| result.result.as_ref())
                .is_some_and(|result| match result {
                    agent::edit_result::Result::Success(success) => {
                        success.before_full_file_content.is_some() || success.diff_string.is_some()
                    }
                    _ => false,
                });
            if structured {
                "Edit"
            } else if call
                .args
                .as_ref()
                .is_some_and(|args| args.stream_content.is_some())
            {
                "Write"
            } else {
                "Edit"
            }
        }
        Some(agent::tool_call::Tool::LsToolCall(_)) => "Ls",
        Some(agent::tool_call::Tool::McpToolCall(_)) => "CallMcpTool",
        Some(agent::tool_call::Tool::ListMcpResourcesToolCall(_)) => "ListMcpResources",
        Some(agent::tool_call::Tool::ReadMcpResourceToolCall(_)) => "FetchMcpResource",
        Some(agent::tool_call::Tool::CreatePlanToolCall(_)) => "CreatePlan",
        Some(agent::tool_call::Tool::AskQuestionToolCall(_)) => "AskQuestion",
        Some(agent::tool_call::Tool::WebSearchToolCall(_)) => "WebSearch",
        Some(agent::tool_call::Tool::WebFetchToolCall(_)) => "WebFetch",
        Some(agent::tool_call::Tool::SwitchModeToolCall(_)) => "SwitchMode",
        Some(agent::tool_call::Tool::GenerateImageToolCall(_)) => "GenerateImage",
        Some(agent::tool_call::Tool::TaskToolCall(_)) => "Task",
        _ => "",
    }
    .to_owned()
}

fn first_non_empty(values: impl IntoIterator<Item = String>) -> String {
    values
        .into_iter()
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
}

fn add_step_blob(graph: &mut BlobGraph, step: agent::ConversationStep) -> Vec<u8> {
    graph.add(step.encode_to_vec())
}

fn filter_checkpoint_tool_replay(messages: Vec<Message>) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut filtered = Vec::with_capacity(messages.len());
    let mut skipped_ids = HashSet::new();
    for mut message in messages {
        if message.role.trim() == "assistant" && !message.tool_calls.is_empty() {
            let mut calls = Vec::with_capacity(message.tool_calls.len());
            for call in message.tool_calls {
                if !should_persist_tool_result_name(&call.function.name) {
                    skipped_ids.insert(call.id.trim().to_owned());
                    continue;
                }
                calls.push(call);
            }
            if calls.is_empty()
                && message.content.trim().is_empty()
                && !has_replayable_reasoning(
                    &message.reasoning_content,
                    &message.reasoning_signature,
                    &message.reasoning_signature_source,
                )
            {
                continue;
            }
            message.tool_calls = calls;
            filtered.push(message);
            continue;
        }
        if message.role.trim() == "tool" {
            if skipped_ids.contains(message.tool_call_id.trim()) {
                continue;
            }
            if !should_persist_tool_result_name(&message.name) {
                continue;
            }
        }
        filtered.push(message);
    }
    filtered
}

fn conversation_plan_bytes(plan: &str) -> Vec<u8> {
    let text = plan.trim();
    if text.is_empty() {
        return Vec::new();
    }
    agent::ConversationPlan {
        plan: text.to_owned(),
    }
    .encode_to_vec()
}

fn project_turns(
    conversation: &ConversationFile,
    graph: &mut BlobGraph,
) -> Result<Vec<Vec<u8>>, String> {
    let entries = without_canceled_turns(&conversation.entries);
    let mut groups: Vec<(i64, Vec<HistoryEntry>)> = Vec::new();
    for entry in entries.as_ref() {
        if entry.turn_seq <= 0 {
            continue;
        }
        if let Some((_, items)) = groups.iter_mut().find(|(turn, _)| *turn == entry.turn_seq) {
            items.push(entry.clone());
        } else {
            groups.push((entry.turn_seq, vec![entry.clone()]));
        }
    }

    let mut turn_ids = Vec::new();
    for (_turn_seq, items) in groups {
        let mut user_message_id = Vec::new();
        let mut turn_request_id = String::new();
        let mut step_ids = Vec::new();
        let mut seen_tool_calls = HashSet::new();
        let mut open_tool_calls = HashSet::new();
        let mut turn = agent::AgentConversationTurnStructure::default();
        for entry in &items {
            if turn_request_id.is_empty() {
                turn_request_id = entry.request_id.trim().to_owned();
            }
            match entry.kind.trim() {
                "user_message" => {
                    let user_message: agent::UserMessage = decode_proto(payload_text(entry))
                        .map_err(|error| format!("decode checkpoint user_message: {error}"))?;
                    user_message_id = graph.add(user_message.encode_to_vec());
                }
                "assistant_text" => {
                    let payload: AssistantTextPayload = payload_of(entry)?;
                    if payload.text.trim().is_empty()
                        && !payload.reasoning_content.trim().is_empty()
                        && !open_tool_calls.is_empty()
                    {
                        continue;
                    }
                    if !payload.reasoning_content.trim().is_empty() {
                        step_ids.push(add_step_blob(
                            graph,
                            thinking_step(&payload.reasoning_content),
                        ));
                    }
                    if payload.text.trim().is_empty() {
                        continue;
                    }
                    step_ids.push(add_step_blob(
                        graph,
                        assistant_step(&rewrite_managed_canvas_links(payload.text.trim())),
                    ));
                }
                "tool_call" => {
                    let payload: ToolPayload = payload_of(entry)?;
                    if !payload.reasoning_content.trim().is_empty() {
                        step_ids.push(add_step_blob(
                            graph,
                            thinking_step(&payload.reasoning_content),
                        ));
                    }
                    let Some(raw) = payload.tool_call else {
                        continue;
                    };
                    let tool_call = upgraded_tool_call(raw.get())
                        .map_err(|error| format!("decode tool_call payload: {error}"))?;
                    if !should_persist_tool_result_name(&first_non_empty([
                        payload.tool_name.clone(),
                        infer_tool_name(&tool_call),
                    ])) {
                        continue;
                    }
                    step_ids.push(add_step_blob(graph, tool_step(tool_call)));
                    let tool_call_id = payload.tool_call_id.trim();
                    if !tool_call_id.is_empty() {
                        seen_tool_calls.insert(tool_call_id.to_owned());
                        open_tool_calls.insert(tool_call_id.to_owned());
                    }
                }
                "tool_result" => {
                    let payload: ToolPayload = payload_of(entry)?;
                    let tool_call_id = payload.tool_call_id.trim();
                    if !tool_call_id.is_empty() && seen_tool_calls.contains(tool_call_id) {
                        open_tool_calls.remove(tool_call_id);
                        continue;
                    }
                    if !payload.reasoning_content.trim().is_empty() {
                        step_ids.push(add_step_blob(
                            graph,
                            thinking_step(&payload.reasoning_content),
                        ));
                    }
                    let Some(raw) = payload.tool_call else {
                        continue;
                    };
                    let tool_call = upgraded_tool_call(raw.get())
                        .map_err(|error| format!("decode tool_result payload: {error}"))?;
                    if !should_persist_tool_result_name(&first_non_empty([
                        payload.tool_name.clone(),
                        infer_tool_name(&tool_call),
                    ])) {
                        continue;
                    }
                    step_ids.push(add_step_blob(graph, tool_step(tool_call)));
                }
                _ => {}
            }
        }
        if user_message_id.is_empty() && step_ids.is_empty() {
            continue;
        }
        turn.user_message = user_message_id;
        turn.steps = step_ids;
        if !turn_request_id.is_empty() {
            turn.request_id = Some(turn_request_id);
        }
        let bytes = agent::ConversationTurnStructure {
            turn: Some(agent::conversation_turn_structure::Turn::AgentConversationTurn(turn)),
        }
        .encode_to_vec();
        turn_ids.push(graph.add(bytes));
    }
    Ok(turn_ids)
}

fn summary_bytes(entries: &[HistoryEntry]) -> Vec<Vec<u8>> {
    entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.kind.trim(),
                "compaction_summary" | "compacted_summary"
            )
        })
        .filter_map(|entry| {
            let payload: SummaryPayload = payload_of(entry).ok()?;
            let bytes = conversation_summary_bytes(&payload.summary);
            (!bytes.is_empty()).then_some(bytes)
        })
        .collect()
}

/// The todo list the conversation currently carries, as Go
/// `projectConversationStructuredState` computes it: runtime_state entries
/// win while they carry one, otherwise the successful CreatePlan/TodoWrite
/// tool results replay it. The local-state tools read it to decide merges.
pub fn project_todos(
    conversation: &ConversationFile,
) -> Result<Vec<cursor_proto::agent::v1::TodoItem>, String> {
    Ok(project_structured_state(conversation)?.todos)
}

/// Go `hasCurrentPlan`: a projection error or a missing conversation reads
/// as no plan.
pub fn project_has_plan(conversation: Option<&ConversationFile>) -> bool {
    let Some(conversation) = conversation else {
        return false;
    };
    project_structured_state(conversation)
        .map(|state| state.has_plan || !state.plans.is_empty())
        .unwrap_or(false)
}

/// Project `conversation` exactly as the checkpoint writer stores it. `today`
/// is the local date root request contexts carry.
pub fn project(
    conversation: &ConversationFile,
    today: &str,
) -> Result<CheckpointProjection, String> {
    let mut graph = BlobGraph::default();
    let replay = project_prompt_replay(conversation, today)
        .map_err(|error| format!("project root prompt replay: {error}"))?;
    let replay = filter_checkpoint_tool_replay(replay);
    let root_prompt_messages_json: Vec<Vec<u8>> = replay.iter().map(replay_message_json).collect();
    let projected_turns = project_turns(conversation, &mut graph)?;
    let mut turns = conversation.imported_turn_ids.clone();
    turns.extend(projected_turns);

    let structured = project_structured_state(conversation)?;
    let summaries = summary_bytes(&conversation.entries);
    let mode = if conversation.mode.trim().is_empty() {
        None
    } else {
        Some(i32::from(parse_mode_alias(&conversation.mode)?))
    };
    let token_details = Some(agent::ConversationTokenDetails {
        used_tokens: conversation.token_details_used_tokens,
        max_tokens: if conversation.token_details_max_tokens > 0 {
            conversation.token_details_max_tokens
        } else {
            crate::compaction_summary::PROJECTED_CONVERSATION_MAX_TOKENS as u32
        },
        ..Default::default()
    });

    let mut state = agent::ConversationStateStructure {
        root_prompt_messages_json,
        turns,
        token_details,
        mode,
        self_summary_count: summaries.len() as u32,
        ..Default::default()
    };
    if !structured.plan_text.is_empty() {
        state.plan =
            Some(conversation_plan_bytes(&structured.plan_text)).filter(|bytes| !bytes.is_empty());
    } else if structured.has_plan {
        state.plan = None;
    }
    if structured.has_todos {
        state.todos = structured
            .todos
            .iter()
            .map(|todo| todo.encode_to_vec())
            .collect();
    }
    if !structured.plans.is_empty() {
        state.plans = structured.plans;
    }
    if let Some(latest) = summaries.last() {
        state.summary = Some(latest.clone());
    }
    if summaries.len() > 1 {
        state.summary_archive = Some(summaries[summaries.len() - 2].clone());
    }
    state.summary_archives = summaries;

    // Go `projector.go`'s communicate-update table: a subagent conversation
    // carries its Task card progress under the parent's Task call id.
    let key = crate::communicate_update::state_key(&conversation.parent_tool_call_id);
    if !key.is_empty()
        && let Some(turn_state) = crate::communicate_update::project_turn_state(conversation)
    {
        state
            .communicate_update_states_by_parent_tool_call_id
            .insert(key, turn_state);
    }

    Ok(CheckpointProjection {
        state,
        blobs: graph.blobs,
    })
}
