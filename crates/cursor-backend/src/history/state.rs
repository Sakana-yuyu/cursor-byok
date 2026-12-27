//! The plan and to-do list a conversation has arrived at (Go
//! `backend/forwarder/state_tools.go`).

use std::collections::{BTreeMap, HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use cursor_proto::agent::v1::{
    CreatePlanArgs, PlanRegistryEntry, ShellOutputNotificationConfig, TodoItem, TodoStatus,
    ToolCall, tool_call::Tool,
};
use prost::Message as _;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use super::wire::{self, Timestamp};
use super::{ConversationFile, StoreError, without_canceled_turns};

#[derive(Default, Deserialize)]
#[serde(default)]
struct RuntimeState {
    plan_text: String,
    #[serde(deserialize_with = "wire::read_plans")]
    plans: BTreeMap<String, PlanRegistryEntry>,
    #[serde(deserialize_with = "wire::read_todos")]
    todos: Vec<TodoItem>,
}

#[derive(Deserialize)]
struct ToolResult {
    tool_call: Option<Box<RawValue>>,
}

#[derive(Default)]
struct State {
    plan_text: String,
    plans: BTreeMap<String, PlanRegistryEntry>,
    todos: Vec<TodoItem>,
}

/// Replays the entries to set the conversation's plan and to-do fields.
pub(super) fn refresh(conversation: &mut ConversationFile) -> Result<(), StoreError> {
    let mut state = State::default();
    for entry in without_canceled_turns(&conversation.entries).iter() {
        let kind = entry.kind.trim();
        if !matches!(kind, "runtime_state" | "tool_result") {
            continue;
        }
        let payload = entry
            .payload
            .as_ref()
            .map_or("null", |payload| payload.get());
        let bad = |reason: String| StoreError::Entry(format!("decode {kind} entry: {reason}"));
        if kind == "runtime_state" {
            let saved: RuntimeState =
                serde_json::from_str(payload).map_err(|error| bad(error.to_string()))?;
            if !saved.plan_text.trim().is_empty() {
                state.plan_text = saved.plan_text.trim().to_owned();
            }
            if !saved.plans.is_empty() {
                state.plans = clean_plans(&saved.plans);
            }
            if !saved.todos.is_empty() {
                state.todos = saved.todos;
            }
            continue;
        }
        let result: ToolResult =
            serde_json::from_str(payload).map_err(|error| bad(error.to_string()))?;
        let Some(call) = result.tool_call else {
            continue;
        };
        let call = read_tool_call(call.get()).map_err(bad)?;
        apply(&mut state, call, entry.created_at).map_err(StoreError::Entry)?;
    }
    conversation.current_plan_text = state.plan_text;
    conversation.current_plans = state.plans;
    conversation.current_todos = state.todos;
    Ok(())
}

fn apply(state: &mut State, call: ToolCall, at: Timestamp) -> Result<(), String> {
    use cursor_proto::agent::v1::{create_plan_result, update_todos_result};
    match call.tool {
        Some(Tool::CreatePlanToolCall(call)) => {
            let Some(result) = call.result else {
                return Ok(());
            };
            let uri = result.plan_uri.trim();
            if !matches!(result.result, Some(create_plan_result::Result::Success(_)))
                || uri.is_empty()
            {
                return Ok(());
            }
            let args = call.args.unwrap_or_default();
            state.plan_text = args.plan.trim().to_owned();
            add_current_plan(&mut state.plans, uri);
            state.todos = normalize(&plan_todos(&args), at);
        }
        Some(Tool::UpdateTodosToolCall(call)) => {
            let Some(update_todos_result::Result::Success(success)) =
                call.result.and_then(|result| result.result)
            else {
                return Ok(());
            };
            let mut todos = normalize(&success.todos, at);
            // A replacement that silently loses unfinished items is applied as
            // a merge instead.
            if !success.was_merge && loses_open_items(&state.todos, &todos) {
                todos = merge(&state.todos, &todos, at)?;
            }
            state.todos = todos;
        }
        _ => {}
    }
    Ok(())
}

fn millis(at: Timestamp) -> i64 {
    let at = if at.is_zero() { Timestamp::now() } else { at };
    (at.0.unix_timestamp_nanos().div_euclid(1_000_000)) as i64
}

fn or_pending(status: i32) -> i32 {
    if status == 0 {
        TodoStatus::Pending.into()
    } else {
        status
    }
}

/// Trims the items and fills in a status and times where they are missing.
fn normalize(items: &[TodoItem], at: Timestamp) -> Vec<TodoItem> {
    let now = millis(at);
    items
        .iter()
        .map(|item| {
            let mut item = item.clone();
            item.id = item.id.trim().to_owned();
            item.content = item.content.trim().to_owned();
            item.status = or_pending(item.status);
            if item.created_at <= 0 {
                item.created_at = now;
            }
            if item.updated_at <= 0 {
                item.updated_at = item.created_at;
            }
            item
        })
        .collect()
}

/// Updates `existing` by id and adds what is new. Fails if an update cannot be
/// applied: no id, or a new item with no content. The updates must be
/// normalized already, which gives them a status and times.
fn merge(
    existing: &[TodoItem],
    updates: &[TodoItem],
    at: Timestamp,
) -> Result<Vec<TodoItem>, String> {
    let mut merged = normalize(existing, at);
    let mut by_id: HashMap<String, usize> = merged
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.id.is_empty())
        .map(|(index, item)| (item.id.clone(), index))
        .collect();
    let now = millis(at);
    for update in updates {
        let id = update.id.trim();
        if id.is_empty() {
            return Err("todo id is required".into());
        }
        let content = update.content.trim();
        if let Some(&index) = by_id.get(id) {
            let item = &mut merged[index];
            if !content.is_empty() {
                item.content = content.to_owned();
            }
            // Updates were normalized, so a status is always there.
            item.status = update.status;
            if !update.dependencies.is_empty() {
                item.dependencies = update.dependencies.clone();
            }
            if item.content.is_empty() {
                return Err("todo content is required".into());
            }
            item.updated_at = now;
            continue;
        }
        if content.is_empty() {
            return Err("todo content is required for new todo".into());
        }
        let mut item = update.clone();
        item.id = id.to_owned();
        item.content = content.to_owned();
        by_id.insert(item.id.clone(), merged.len());
        merged.push(item);
    }
    Ok(merged)
}

fn loses_open_items(existing: &[TodoItem], replacement: &[TodoItem]) -> bool {
    let finished = [
        i32::from(TodoStatus::Completed),
        i32::from(TodoStatus::Cancelled),
    ];
    let kept: HashSet<&str> = replacement.iter().map(|item| item.id.trim()).collect();
    existing
        .iter()
        .filter(|item| !finished.contains(&item.status))
        .map(|item| item.id.trim())
        .any(|id| !id.is_empty() && !kept.contains(id))
}

fn plan_todos(args: &CreatePlanArgs) -> Vec<TodoItem> {
    if !args.todos.is_empty() {
        return args.todos.clone();
    }
    args.phases
        .iter()
        .flat_map(|phase| phase.todos.clone())
        .collect()
}

/// Trims keys and entries; an entry without an id takes its key.
pub(super) fn clean_plans(
    plans: &BTreeMap<String, PlanRegistryEntry>,
) -> BTreeMap<String, PlanRegistryEntry> {
    plans
        .iter()
        .filter(|(key, _)| !key.trim().is_empty())
        .map(|(key, plan)| {
            let key = key.trim().to_owned();
            let id = match plan.id.trim() {
                "" => key.clone(),
                id => id.to_owned(),
            };
            let path = plan.path.trim().to_owned();
            (key, PlanRegistryEntry { id, path })
        })
        .collect()
}

/// Points the current plan at `uri`, reusing the only key there is.
fn add_current_plan(plans: &mut BTreeMap<String, PlanRegistryEntry>, uri: &str) {
    let key = match plans.keys().next() {
        Some(only) if plans.len() == 1 => only.clone(),
        _ => "current".to_owned(),
    };
    let entry = PlanRegistryEntry {
        id: key.clone(),
        path: uri.to_owned(),
    };
    plans.insert(key, entry);
}

/// Reads a stored tool call, including shell calls written when the output
/// notification was stored as protobuf bytes.
fn read_tool_call(json: &str) -> Result<ToolCall, String> {
    let mut value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    upgrade_shell_notification(&mut value);
    cursor_proto::from_json(value).map_err(|error| error.to_string())
}

fn upgrade_shell_notification(call: &mut Value) {
    fn field<'a>(value: &'a mut Value, camel: &str, snake: &str) -> Option<&'a mut Value> {
        let object = value.as_object_mut()?;
        let key = match (object.contains_key(camel), object.contains_key(snake)) {
            (true, _) => camel,
            (false, true) => snake,
            _ => return None,
        };
        object.get_mut(key)
    }
    let notification = field(call, "shellToolCall", "shell_tool_call")
        .and_then(|shell| field(shell, "args", "args"))
        .and_then(|args| field(args, "outputNotification", "output_notification"));
    let Some(notification) = notification else {
        return;
    };
    let Some(encoded) = notification.as_str() else {
        return;
    };
    let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(encoded).ok());
    let config = bytes.and_then(|bytes| ShellOutputNotificationConfig::decode(&bytes[..]).ok());
    if let Some(json) = config.and_then(|config| cursor_proto::to_json(&config).ok()) {
        *notification = json;
    }
}
