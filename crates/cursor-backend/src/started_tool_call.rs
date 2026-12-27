//! The tool call the client is shown when the model starts one (Go
//! `buildStartedToolCall`). Arguments are read the way Go's `encoding/json`
//! reads them into the matching struct: a value of the wrong type leaves
//! its field alone, a repeated key is last-wins, and bad syntax reads
//! nothing.
//!
//! A tool the client has no card for comes out as `None`.

use cursor_proto::agent::v1 as agent;
use cursor_proto::agent::v1::tool_call::Tool;
use serde_json::Value;

use crate::go_decode::members;
use crate::shell_circuit::lower;

/// The members of `raw` that name one of `fields` (in any case), in the
/// order written; nothing unless `raw` is a JSON object.
fn read(raw: &str, fields: &[&'static str]) -> Vec<(&'static str, Value)> {
    read_raw(raw, fields)
        .into_iter()
        .map(|(field, value, _)| (field, value))
        .collect()
}

/// [`read`], with each value's own text too (a nested object may repeat keys).
fn read_raw(raw: &str, fields: &[&'static str]) -> Vec<(&'static str, Value, String)> {
    if !matches!(serde_json::from_str::<Value>(raw), Ok(Value::Object(_))) {
        return Vec::new();
    }
    members(raw)
        .into_iter()
        .filter_map(|(name, value)| {
            let name = lower(&name);
            let field = fields.iter().find(|field| lower(field) == name)?;
            Some((
                *field,
                serde_json::from_str(value.get()).ok()?,
                value.get().to_owned(),
            ))
        })
        .collect()
}

fn set_text(slot: &mut String, value: &Value) {
    if let Value::String(text) = value {
        *slot = text.clone();
    }
}

fn set_list(slot: &mut Vec<String>, value: &Value) {
    match value {
        // Elements are read into the slots the list already has, so one of
        // the wrong type keeps what was there.
        Value::Array(items) => {
            let old = std::mem::take(slot);
            *slot = items
                .iter()
                .enumerate()
                .map(|(i, item)| match item {
                    Value::String(text) => text.clone(),
                    _ => old.get(i).cloned().unwrap_or_default(),
                })
                .collect();
        }
        Value::Null => slot.clear(),
        _ => {}
    }
}

fn set_bool(slot: &mut bool, value: &Value) {
    if let Value::Bool(flag) = value {
        *slot = *flag;
    }
}

fn set_u32(slot: &mut u32, value: &Value) {
    if let Some(number) = value.as_u64().and_then(|n| u32::try_from(n).ok()) {
        *slot = number;
    }
}

/// A pointer field: `null` clears it, and any other value allocates it
/// before it is checked, so one of the wrong type leaves a zero.
fn set_f64(slot: &mut Option<f64>, value: &Value) {
    match value {
        Value::Null => *slot = None,
        Value::Number(number) => *slot = number.as_f64(),
        _ => {
            slot.get_or_insert(0.0);
        }
    }
}

fn set_i32(slot: &mut Option<i32>, value: &Value) {
    match value {
        Value::Null => *slot = None,
        other => {
            let number = other.as_i64().and_then(|n| i32::try_from(n).ok());
            match number {
                Some(number) => *slot = Some(number),
                None => {
                    slot.get_or_insert(0);
                }
            }
        }
    }
}

/// Go's `stringPtr`: trimmed, and nothing when blank.
fn string_ptr(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn literal_string_ptr(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

#[derive(Default)]
struct Notify {
    pattern: String,
    reason: String,
    debounce_ms: Option<f64>,
    notification_limit: Option<i32>,
}

fn notification_config(input: Option<&Notify>) -> Option<agent::ShellOutputNotificationConfig> {
    let input = input?;
    let pattern = input.pattern.trim();
    let reason = input.reason.trim();
    if pattern.is_empty() || reason.is_empty() {
        return None;
    }
    let debounce = input.debounce_ms.map(|ms| (ms / 1000.0).max(5.0));
    Some(agent::ShellOutputNotificationConfig {
        pattern: pattern.to_owned(),
        reason: reason.to_owned(),
        debounce,
        notification_limit: input.notification_limit,
    })
}

fn recording_mode(mode: &str) -> agent::RecordingMode {
    match crate::skill_store::go_lower(mode.trim()).as_str() {
        "save_recording" | "save" | "stop" => agent::RecordingMode::SaveRecording,
        "discard_recording" | "discard" => agent::RecordingMode::DiscardRecording,
        _ => agent::RecordingMode::StartRecording,
    }
}

/// A JSON value as the protobuf `Value` Go's `structpb.NewValue` makes of it.
pub fn struct_value(value: &Value) -> prost_types::Value {
    use prost_types::value::Kind;
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(flag) => Kind::BoolValue(*flag),
        Value::Number(number) => Kind::NumberValue(number.as_f64().unwrap_or_default()),
        Value::String(text) => Kind::StringValue(text.clone()),
        Value::Array(items) => Kind::ListValue(prost_types::ListValue {
            values: items.iter().map(struct_value).collect(),
        }),
        Value::Object(map) => Kind::StructValue(prost_types::Struct {
            fields: map
                .iter()
                .map(|(key, item)| (key.clone(), struct_value(item)))
                .collect(),
        }),
    };
    prost_types::Value { kind: Some(kind) }
}

fn canonical_mcp_name(server: &str, tool: &str) -> String {
    let (server, tool) = (server.trim(), tool.trim());
    if tool.is_empty() {
        String::new()
    } else if server.is_empty() {
        tool.to_owned()
    } else {
        format!("{server}-{tool}")
    }
}

fn call(tool: Tool) -> Option<agent::ToolCall> {
    Some(agent::ToolCall {
        tool: Some(tool),
        ..Default::default()
    })
}

/// A `*string` field: `null` clears it, text sets it, and anything else
/// allocates it empty.
fn set_text_ptr(slot: &mut Option<String>, value: &Value) {
    match value {
        Value::Null => *slot = None,
        Value::String(text) => *slot = Some(text.clone()),
        _ => {
            slot.get_or_insert_with(String::new);
        }
    }
}

/// The elements of a list of messages are read into the ones the list
/// already has; a `null` element empties its place.
fn set_elements<T: Default + Clone>(
    slot: &mut Vec<T>,
    value: &Value,
    text: &str,
    mut apply: impl FnMut(&mut T, &str, &Value),
) {
    match value {
        Value::Array(items) => {
            let old = std::mem::take(slot);
            let raw_items: Vec<Box<serde_json::value::RawValue>> =
                serde_json::from_str(text).unwrap_or_default();
            *slot = items
                .iter()
                .zip(raw_items)
                .enumerate()
                .map(|(i, (item, raw_item))| {
                    let mut element = if item.is_null() {
                        T::default()
                    } else {
                        old.get(i).cloned().unwrap_or_default()
                    };
                    apply(&mut element, raw_item.get(), item);
                    element
                })
                .collect();
        }
        Value::Null => slot.clear(),
        _ => {}
    }
}

fn set_questions(slot: &mut Vec<agent::ask_question_args::Question>, value: &Value, text: &str) {
    set_elements(slot, value, text, |question, text, item| {
        if !item.is_object() {
            return;
        }
        let fields = [
            "id",
            "prompt",
            "options",
            "allow_multiple",
            "prompt_markdown",
        ];
        for (field, value, text) in read_raw(text, &fields) {
            match field {
                "id" => set_text(&mut question.id, &value),
                "prompt" => set_text(&mut question.prompt, &value),
                "allow_multiple" => set_bool(&mut question.allow_multiple, &value),
                "prompt_markdown" => set_text_ptr(&mut question.prompt_markdown, &value),
                _ => set_elements(
                    &mut question.options,
                    &value,
                    &text,
                    |option, text, item| {
                        if !item.is_object() {
                            return;
                        }
                        for (field, value) in read(text, &["id", "label"]) {
                            if field == "id" {
                                set_text(&mut option.id, &value);
                            } else {
                                set_text(&mut option.label, &value);
                            }
                        }
                    },
                ),
            }
        }
    });
}

/// The arguments of a `Read`, as far as they were usable.
fn read_args(args: &crate::bridge::args::Args) -> agent::ReadToolArgs {
    use crate::bridge::args;
    let mut out = agent::ReadToolArgs {
        path: args::string(args, &["path", "file_path", "filePath"])
            .trim()
            .to_owned(),
        ..Default::default()
    };
    if out.path.is_empty() {
        return out;
    }
    match args::int32(args, &["offset"]) {
        Ok(offset) => out.offset = offset,
        Err(_) => return out,
    }
    if let Ok(Some(limit)) = args::uint32(args, &["limit"]) {
        out.limit = i32::try_from(limit).ok();
    }
    out
}

/// Go's `DecodeCreatePlanArgsJSON`: the plan read straight into the
/// message first, which any value of the wrong type spoils, and then, if it
/// did, by a lenient reading that accepts aliases and strings for numbers.
/// `None` is the error.
pub(crate) fn create_plan_args(raw: &str) -> Option<agent::CreatePlanArgs> {
    if raw.trim().is_empty() {
        return Some(agent::CreatePlanArgs::default());
    }
    let parsed = serde_json::from_str::<Value>(raw).ok()?;
    match &parsed {
        Value::Null => return Some(agent::CreatePlanArgs::default()),
        Value::Object(_) => {}
        _ => return None,
    }
    let (direct, failed) = create_plan_direct(raw);
    if !failed {
        return Some(direct);
    }
    create_plan_lenient(parsed.as_object()?)
}

fn create_plan_direct(raw: &str) -> (agent::CreatePlanArgs, bool) {
    let failed = std::cell::Cell::new(false);
    let mut out = agent::CreatePlanArgs::default();
    let text_field = |slot: &mut String, value: &Value| {
        if !matches!(value, Value::String(_) | Value::Null) {
            failed.set(true);
        }
        set_text(slot, value);
    };
    let fields = ["plan", "todos", "overview", "name", "is_project", "phases"];
    for (field, value, text) in read_raw(raw, &fields) {
        match field {
            "plan" => text_field(&mut out.plan, &value),
            "overview" => text_field(&mut out.overview, &value),
            "name" => text_field(&mut out.name, &value),
            "is_project" => {
                if !matches!(value, Value::Bool(_) | Value::Null) {
                    failed.set(true);
                }
                set_bool(&mut out.is_project, &value);
            }
            "todos" => direct_todos(&mut out.todos, &value, &text, &failed),
            _ => {
                if !matches!(value, Value::Array(_) | Value::Null) {
                    failed.set(true);
                }
                set_elements(&mut out.phases, &value, &text, |phase, text, item| {
                    if item.is_null() {
                        return;
                    }
                    if !item.is_object() {
                        failed.set(true);
                        return;
                    }
                    for (field, value, text) in read_raw(text, &["name", "todos"]) {
                        if field == "name" {
                            if !matches!(value, Value::String(_) | Value::Null) {
                                failed.set(true);
                            }
                            set_text(&mut phase.name, &value);
                        } else {
                            direct_todos(&mut phase.todos, &value, &text, &failed);
                        }
                    }
                });
            }
        }
    }
    (out, failed.get())
}

fn direct_todos(
    slot: &mut Vec<agent::TodoItem>,
    value: &Value,
    text: &str,
    failed: &std::cell::Cell<bool>,
) {
    if !matches!(value, Value::Array(_) | Value::Null) {
        failed.set(true);
    }
    set_elements(slot, value, text, |todo, text, item| {
        if item.is_null() {
            return;
        }
        if !item.is_object() {
            failed.set(true);
            return;
        }
        let fields = [
            "id",
            "content",
            "status",
            "created_at",
            "updated_at",
            "dependencies",
        ];
        for (field, value) in read(text, &fields) {
            match field {
                "id" | "content" => {
                    if !matches!(value, Value::String(_) | Value::Null) {
                        failed.set(true);
                    }
                    set_text(
                        if field == "id" {
                            &mut todo.id
                        } else {
                            &mut todo.content
                        },
                        &value,
                    );
                }
                "status" => match value.as_i64().map(i32::try_from) {
                    Some(Ok(status)) => todo.status = status,
                    _ if value.is_null() => {}
                    _ => failed.set(true),
                },
                "created_at" | "updated_at" => match value.as_i64() {
                    Some(number) => {
                        if field == "created_at" {
                            todo.created_at = number;
                        } else {
                            todo.updated_at = number;
                        }
                    }
                    None if value.is_null() => {}
                    None => failed.set(true),
                },
                _ => {
                    let bad = match &value {
                        Value::Array(items) => items
                            .iter()
                            .any(|item| !matches!(item, Value::String(_) | Value::Null)),
                        Value::Null => false,
                        _ => true,
                    };
                    if bad {
                        failed.set(true);
                    }
                    set_list(&mut todo.dependencies, &value);
                }
            }
        }
    });
}

fn lenient_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

fn lenient_todos(value: Option<&Value>) -> Option<Vec<agent::TodoItem>> {
    let items = match value {
        None | Some(Value::Null) => return Some(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return None,
    };
    let mut todos = Vec::new();
    for item in items {
        let Value::Object(object) = item else {
            return None;
        };
        let get = |keys: &[&str]| keys.iter().find_map(|key| object.get(*key));
        let dependencies = match get(&["dependencies"]) {
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| lenient_text(Some(item)).trim().to_owned())
                .filter(|text| !text.is_empty())
                .collect(),
            _ => Vec::new(),
        };
        todos.push(agent::TodoItem {
            id: lenient_text(get(&["id"])).trim().to_owned(),
            content: lenient_text(get(&["content"])).trim().to_owned(),
            status: crate::todo_args::status_from_value(get(&["status"])).ok()?,
            created_at: crate::todo_args::int64_value(get(&["created_at", "createdAt"])),
            updated_at: crate::todo_args::int64_value(get(&["updated_at", "updatedAt"])),
            dependencies,
        });
    }
    Some(todos)
}

fn create_plan_lenient(payload: &serde_json::Map<String, Value>) -> Option<agent::CreatePlanArgs> {
    let get = |keys: &[&str]| keys.iter().find_map(|key| payload.get(*key));
    let todos = lenient_todos(get(&["todos"]))?;
    let phases = match get(&["phases"]) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut phases = Vec::new();
            for item in items {
                let Value::Object(object) = item else {
                    return None;
                };
                phases.push(agent::Phase {
                    name: lenient_text(object.get("name")).trim().to_owned(),
                    todos: lenient_todos(object.get("todos"))?,
                });
            }
            phases
        }
        Some(_) => return None,
    };
    let is_project = match get(&["is_project", "isProject"]) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    };
    Some(agent::CreatePlanArgs {
        plan: lenient_text(get(&["plan"])),
        overview: lenient_text(get(&["overview"])),
        name: lenient_text(get(&["name"])).trim().to_owned(),
        is_project,
        todos,
        phases,
    })
}

/// The call the client shows when `tool_name` starts with `args_json`.
pub fn build(call_id: &str, tool_name: &str, args_json: &str) -> Option<agent::ToolCall> {
    let raw = args_json;
    match tool_name.trim() {
        "Delete" => {
            let mut path = String::new();
            for (_, value) in read(raw, &["path"]) {
                set_text(&mut path, &value);
            }
            call(Tool::DeleteToolCall(agent::DeleteToolCall {
                args: Some(agent::DeleteArgs {
                    path: path.trim().to_owned(),
                    tool_call_id: call_id.to_owned(),
                }),
                ..Default::default()
            }))
        }
        "Shell" => {
            let (mut command, mut description, mut cwd) =
                (String::new(), String::new(), String::new());
            let mut notify: Option<Notify> = None;
            let fields = [
                "command",
                "description",
                "working_directory",
                "notify_on_output",
            ];
            for (field, value, text) in read_raw(raw, &fields) {
                match field {
                    "command" => set_text(&mut command, &value),
                    "description" => set_text(&mut description, &value),
                    "working_directory" => set_text(&mut cwd, &value),
                    _ => match &value {
                        Value::Null => notify = None,
                        Value::Object(_) => {
                            let inner = notify.get_or_insert_with(Notify::default);
                            let names = ["pattern", "reason", "debounce_ms", "notification_limit"];
                            for (name, item) in read(&text, &names) {
                                match name {
                                    "pattern" => set_text(&mut inner.pattern, &item),
                                    "reason" => set_text(&mut inner.reason, &item),
                                    "debounce_ms" => set_f64(&mut inner.debounce_ms, &item),
                                    _ => set_i32(&mut inner.notification_limit, &item),
                                }
                            }
                        }
                        _ => {
                            notify.get_or_insert_with(Notify::default);
                        }
                    },
                }
            }
            call(Tool::ShellToolCall(agent::ShellToolCall {
                args: Some(agent::ShellArgs {
                    command: command.trim().to_owned(),
                    working_directory: cwd.trim().to_owned(),
                    tool_call_id: call_id.to_owned(),
                    description: string_ptr(&description),
                    output_notification: notification_config(notify.as_ref()),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "WriteShellStdin" => {
            let (mut shell_id, mut chars) = (0, String::new());
            for (field, value) in read(raw, &["shell_id", "chars"]) {
                if field == "shell_id" {
                    set_u32(&mut shell_id, &value);
                } else {
                    set_text(&mut chars, &value);
                }
            }
            call(Tool::WriteShellStdinToolCall(
                agent::WriteShellStdinToolCall {
                    args: Some(agent::WriteShellStdinArgs { shell_id, chars }),
                    ..Default::default()
                },
            ))
        }
        "Ls" => {
            let (mut path, mut ignore) = (String::new(), Vec::new());
            for (field, value) in read(raw, &["path", "ignore"]) {
                if field == "path" {
                    set_text(&mut path, &value);
                } else {
                    set_list(&mut ignore, &value);
                }
            }
            call(Tool::LsToolCall(agent::LsToolCall {
                args: Some(agent::LsArgs {
                    path: path.trim().to_owned(),
                    ignore,
                    tool_call_id: call_id.to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "Write" => {
            let (mut path, mut contents) = (String::new(), String::new());
            for (field, value) in read(raw, &["path", "contents"]) {
                if field == "path" {
                    set_text(&mut path, &value);
                } else {
                    set_text(&mut contents, &value);
                }
            }
            call(Tool::EditToolCall(agent::EditToolCall {
                args: Some(agent::EditArgs {
                    path: path.trim().to_owned(),
                    stream_content: literal_string_ptr(&contents),
                }),
                ..Default::default()
            }))
        }
        "PatchEdit" => {
            let (mut file_path, mut path) = (String::new(), String::new());
            for (field, value) in read(raw, &["file_path", "path"]) {
                if field == "file_path" {
                    set_text(&mut file_path, &value);
                } else {
                    set_text(&mut path, &value);
                }
            }
            let chosen = if file_path.trim().is_empty() {
                path.trim()
            } else {
                file_path.trim()
            };
            call(Tool::EditToolCall(agent::EditToolCall {
                args: Some(agent::EditArgs {
                    path: chosen.to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "CallMcpTool" => {
            let (mut server, mut name) = (String::new(), String::new());
            let mut arguments = None;
            for (field, value) in read(raw, &["server", "toolName", "arguments"]) {
                match field {
                    "server" => set_text(&mut server, &value),
                    "toolName" => set_text(&mut name, &value),
                    _ => match &value {
                        // A repeated object adds its keys to the map already read.
                        Value::Object(map) => {
                            let merged = arguments.get_or_insert_with(serde_json::Map::new);
                            merged.extend(map.iter().map(|(k, v)| (k.clone(), v.clone())));
                        }
                        Value::Null => arguments = None,
                        _ => {}
                    },
                }
            }
            let args = match &arguments {
                Some(map) => map
                    .iter()
                    .map(|(key, item)| (key.clone(), struct_value(item)))
                    .collect(),
                _ => Default::default(),
            };
            call(Tool::McpToolCall(agent::McpToolCall {
                args: Some(agent::McpArgs {
                    name: canonical_mcp_name(&server, &name),
                    args,
                    tool_call_id: call_id.to_owned(),
                    provider_identifier: server.trim().to_owned(),
                    tool_name: name.trim().to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "ListMcpResources" => {
            let mut server = String::new();
            for (_, value) in read(raw, &["server"]) {
                set_text(&mut server, &value);
            }
            call(Tool::ListMcpResourcesToolCall(
                agent::ListMcpResourcesToolCall {
                    args: Some(agent::ListMcpResourcesExecArgs {
                        server: string_ptr(&server),
                    }),
                    ..Default::default()
                },
            ))
        }
        "FetchMcpResource" => {
            let (mut server, mut uri, mut download) = (String::new(), String::new(), String::new());
            for (field, value) in read(raw, &["server", "uri", "downloadPath"]) {
                match field {
                    "server" => set_text(&mut server, &value),
                    "uri" => set_text(&mut uri, &value),
                    _ => set_text(&mut download, &value),
                }
            }
            call(Tool::ReadMcpResourceToolCall(
                agent::ReadMcpResourceToolCall {
                    args: Some(agent::ReadMcpResourceExecArgs {
                        server: server.trim().to_owned(),
                        uri: uri.trim().to_owned(),
                        download_path: string_ptr(&download),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))
        }
        name @ ("CreatePr" | "UpdatePr") => {
            let (mut title, mut body, mut base, mut branch) =
                (String::new(), String::new(), String::new(), String::new());
            let (mut repo, mut pr_url) = (String::new(), String::new());
            let (mut add, mut remove) = (Vec::new(), Vec::new());
            let mut draft = false;
            let fields = [
                "title",
                "body",
                "base_branch",
                "draft",
                "branch_name",
                "add_labels",
                "remove_labels",
                "repo_url",
                "pr_url",
            ];
            for (field, value) in read(raw, &fields) {
                match field {
                    "title" => set_text(&mut title, &value),
                    "body" => set_text(&mut body, &value),
                    "base_branch" => set_text(&mut base, &value),
                    "draft" => set_bool(&mut draft, &value),
                    "branch_name" => set_text(&mut branch, &value),
                    "add_labels" => set_list(&mut add, &value),
                    "remove_labels" => set_list(&mut remove, &value),
                    "repo_url" => set_text(&mut repo, &value),
                    _ => set_text(&mut pr_url, &value),
                }
            }
            let action = if name == "CreatePr" {
                agent::pr_management_args::Action::CreatePr(agent::CreatePrAction {
                    title: title.trim().to_owned(),
                    body: body.trim().to_owned(),
                    base_branch: string_ptr(&base),
                    draft: draft.then_some(true),
                    branch_name: branch.trim().to_owned(),
                    add_labels: add,
                    repo_url: string_ptr(&repo),
                    ..Default::default()
                })
            } else {
                agent::pr_management_args::Action::UpdatePr(agent::UpdatePrAction {
                    pr_url: string_ptr(&pr_url),
                    title: string_ptr(&title),
                    body: string_ptr(&body),
                    base_branch: string_ptr(&base),
                    branch_name: string_ptr(&branch),
                    add_labels: add,
                    remove_labels: remove,
                    repo_url: string_ptr(&repo),
                    ..Default::default()
                })
            };
            call(Tool::PrManagementToolCall(agent::PrManagementToolCall {
                args: Some(agent::PrManagementArgs {
                    tool_call_id: call_id.to_owned(),
                    action: Some(action),
                }),
                ..Default::default()
            }))
        }
        "Fetch" => {
            let mut url = String::new();
            for (_, value) in read(raw, &["url"]) {
                set_text(&mut url, &value);
            }
            call(Tool::FetchToolCall(agent::FetchToolCall {
                args: Some(agent::FetchArgs {
                    url: url.trim().to_owned(),
                    tool_call_id: call_id.to_owned(),
                }),
                ..Default::default()
            }))
        }
        "RecordScreen" => {
            let (mut mode, mut save_as) = (String::new(), String::new());
            for (field, value) in read(raw, &["mode", "save_as_filename"]) {
                if field == "mode" {
                    set_text(&mut mode, &value);
                } else {
                    set_text(&mut save_as, &value);
                }
            }
            call(Tool::RecordScreenToolCall(agent::RecordScreenToolCall {
                args: Some(agent::RecordScreenArgs {
                    mode: recording_mode(&mode) as i32,
                    tool_call_id: call_id.to_owned(),
                    save_as_filename: string_ptr(&save_as),
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "ComputerUse" => call(Tool::ComputerUseToolCall(agent::ComputerUseToolCall {
            args: Some(agent::ComputerUseArgs {
                tool_call_id: call_id.to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })),
        "Glob" => {
            let args = match crate::bridge::args::decode(raw) {
                Ok(args) => {
                    let text =
                        |keys: &[&str]| crate::bridge::args::string(&args, keys).trim().to_owned();
                    let directory = text(&["target_directory", "targetDirectory", "path"]);
                    agent::GlobToolArgs {
                        target_directory: (!directory.is_empty()).then_some(directory),
                        glob_pattern: text(&["glob_pattern", "globPattern", "pattern"]),
                    }
                }
                Err(_) => agent::GlobToolArgs::default(),
            };
            call(Tool::GlobToolCall(agent::GlobToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "Grep" => {
            let args = match crate::bridge::args::decode(raw) {
                Ok(args) => crate::bridge::grep(&args, call_id).0,
                Err(_) => agent::GrepArgs {
                    tool_call_id: call_id.to_owned(),
                    ..Default::default()
                },
            };
            call(Tool::GrepToolCall(agent::GrepToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "Read" => {
            let args = match crate::bridge::args::decode(raw) {
                Ok(args) => read_args(&args),
                Err(_) => agent::ReadToolArgs::default(),
            };
            call(Tool::ReadToolCall(agent::ReadToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "TodoWrite" => call(Tool::UpdateTodosToolCall(agent::UpdateTodosToolCall {
            args: crate::todo_args::decode_update_todos(raw)
                .ok()
                .map(|(args, _)| args),
            ..Default::default()
        })),
        "ReadTodos" => call(Tool::ReadTodosToolCall(agent::ReadTodosToolCall {
            args: crate::todo_args::decode_read_todos(raw).ok(),
            ..Default::default()
        })),
        "WebSearch" => {
            let mut args = agent::WebSearchArgs::default();
            for (field, value) in read(raw, &["search_term", "tool_call_id"]) {
                if field == "search_term" {
                    set_text(&mut args.search_term, &value);
                } else {
                    set_text(&mut args.tool_call_id, &value);
                }
            }
            call(Tool::WebSearchToolCall(agent::WebSearchToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "WebFetch" => {
            let mut args = agent::WebFetchArgs::default();
            for (field, value) in read(raw, &["url", "tool_call_id"]) {
                if field == "url" {
                    set_text(&mut args.url, &value);
                } else {
                    set_text(&mut args.tool_call_id, &value);
                }
            }
            call(Tool::WebFetchToolCall(agent::WebFetchToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "SwitchMode" => {
            let mut args = agent::SwitchModeArgs::default();
            for (field, value) in read(raw, &["target_mode_id", "explanation", "tool_call_id"]) {
                match field {
                    "target_mode_id" => set_text(&mut args.target_mode_id, &value),
                    "explanation" => set_text_ptr(&mut args.explanation, &value),
                    _ => {}
                }
            }
            args.tool_call_id = call_id.to_owned();
            call(Tool::SwitchModeToolCall(agent::SwitchModeToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "AskQuestion" => {
            let mut args = agent::AskQuestionArgs::default();
            let fields = [
                "title",
                "questions",
                "run_async",
                "async_original_tool_call_id",
            ];
            for (field, value, text) in read_raw(raw, &fields) {
                match field {
                    "title" => set_text(&mut args.title, &value),
                    "run_async" => set_bool(&mut args.run_async, &value),
                    "async_original_tool_call_id" => {
                        set_text(&mut args.async_original_tool_call_id, &value);
                    }
                    _ => set_questions(&mut args.questions, &value, &text),
                }
            }
            call(Tool::AskQuestionToolCall(agent::AskQuestionToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "Task" => {
            let mut args = crate::delegation_aggregate::task_args(raw);
            let identity = crate::delegation_aggregate::subagent_id(call_id);
            if !identity.trim().is_empty() {
                args.agent_id = Some(identity.trim().to_owned());
            }
            call(Tool::TaskToolCall(agent::TaskToolCall {
                args: Some(args),
                ..Default::default()
            }))
        }
        "GenerateImage" => {
            let (mut description, mut file_path, mut image_data) =
                (String::new(), String::new(), String::new());
            let mut paths: Vec<String> = Vec::new();
            let mut failed = false;
            if !raw.is_empty() {
                match serde_json::from_str::<Value>(raw) {
                    Ok(Value::Object(_)) => {}
                    Ok(Value::Null) => {}
                    _ => failed = true,
                }
            }
            for (field, value) in read(
                raw,
                &[
                    "description",
                    "file_path",
                    "reference_image_paths",
                    "image_data",
                ],
            ) {
                let wrong = match (&value, field) {
                    (Value::Null, _) => false,
                    (Value::String(_), "description" | "file_path" | "image_data") => false,
                    (Value::Array(items), "reference_image_paths") => items
                        .iter()
                        .any(|item| !matches!(item, Value::String(_) | Value::Null)),
                    _ => true,
                };
                failed |= wrong;
                match field {
                    "description" => set_text(&mut description, &value),
                    "file_path" => set_text(&mut file_path, &value),
                    "image_data" => set_text(&mut image_data, &value),
                    _ => set_list(&mut paths, &value),
                }
            }
            if !failed {
                paths = paths
                    .iter()
                    .map(|path| path.trim().to_owned())
                    .filter(|path| !path.is_empty())
                    .collect();
            }
            call(Tool::GenerateImageToolCall(agent::GenerateImageToolCall {
                args: Some(agent::GenerateImageArgs {
                    description: description.trim().to_owned(),
                    file_path: string_ptr(&file_path),
                    reference_image_paths: paths,
                    ..Default::default()
                }),
                ..Default::default()
            }))
        }
        "CreatePlan" => call(Tool::CreatePlanToolCall(agent::CreatePlanToolCall {
            args: Some(create_plan_args(raw).unwrap_or_default()),
            ..Default::default()
        })),
        "AwaitShell" => {
            let args = crate::await_shell::decode_args(raw).unwrap_or(crate::await_shell::Args {
                shell_id: String::new(),
                task_id: String::new(),
                block_until_ms: None,
                pattern: String::new(),
            });
            let client = crate::await_shell::client_args(&args);
            call(Tool::AwaitToolCall(agent::AwaitToolCall {
                args: Some(agent::AwaitArgs {
                    task_id: client.task_id,
                    block_until_ms: client.block_until_ms,
                    regex: client.regex,
                }),
                ..Default::default()
            }))
        }
        "send_final_summary" => {
            let summary = match crate::final_summary::prepare(raw) {
                crate::final_summary::Outcome::Success { summary } => summary,
                crate::final_summary::Outcome::Error(_) => None,
            };
            call(Tool::SendFinalSummaryToolCall(
                agent::SendFinalSummaryToolCall {
                    args: Some(agent::SendFinalSummaryArgs {
                        final_summary: summary,
                    }),
                    ..Default::default()
                },
            ))
        }
        crate::communicate_update::TOOL_NAME => {
            let args = match crate::communicate_update::decode_args(raw) {
                Ok(args) => agent::CommunicateUpdateArgs {
                    current_step: Some(args.current_step),
                    final_summary: args.final_summary,
                    completed_subtitle: args.completed_subtitle,
                },
                Err(_) => agent::CommunicateUpdateArgs::default(),
            };
            call(Tool::CommunicateUpdateToolCall(
                agent::CommunicateUpdateToolCall {
                    args: Some(args),
                    ..Default::default()
                },
            ))
        }
        _ => None,
    }
}
