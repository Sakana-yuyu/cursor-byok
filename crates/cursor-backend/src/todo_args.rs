//! The arguments of `TodoWrite` and `ReadTodos` (Go `state_tools.go`).

use cursor_proto::agent::v1 as agent;
use serde_json::{Map, Value};

use crate::go_fmt::quoted;
use crate::skill_store::go_lower;

/// The object `raw` holds; no input and `null` are an empty one.
fn decode_object(raw: &str) -> Result<Map<String, Value>, String> {
    if raw.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(Value::Null) => Ok(Map::new()),
        Ok(_) => Err("json: cannot unmarshal into Go value of type map[string]interface {}".into()),
        Err(error) => Err(error.to_string()),
    }
}

/// The first of `aliases` that is present, even when it is `null`.
fn by_alias<'a>(map: &'a Map<String, Value>, aliases: &[&str]) -> Option<&'a Value> {
    aliases.iter().find_map(|alias| map.get(*alias))
}

fn string_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| string_value(Some(item)))
        .filter(|text| !text.is_empty())
        .collect()
}

/// Go's `strconv.ParseBool`, false for anything it refuses.
fn bool_value(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => {
            matches!(text.trim(), "1" | "t" | "T" | "TRUE" | "true" | "True")
        }
        _ => false,
    }
}

/// A number as Go's `int64(float64)` makes it on amd64.
fn float_to_i64(number: f64) -> i64 {
    if number.is_nan() || number >= 9.223372036854776e18 || number < -9.223372036854776e18 {
        i64::MIN
    } else {
        number as i64
    }
}

fn float_to_i32(number: f64) -> i32 {
    if number.is_nan() || number >= 2147483648.0 || number <= -2147483649.0 {
        i32::MIN
    } else {
        number as i32
    }
}

pub(crate) fn int64_value(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => float_to_i64(number.as_f64().unwrap_or_default()),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Go's `TodoStatusFromString`.
fn status_from_string(raw: &str) -> Result<i32, String> {
    let normalized = go_lower(raw.trim());
    if matches!(
        normalized.as_str(),
        "" | "unspecified" | "todo_status_unspecified"
    ) {
        return Ok(0);
    }
    if let Ok(number) = normalized.parse::<i32>() {
        return Ok(number);
    }
    Ok(match normalized.as_str() {
        "pending" | "todo_status_pending" => agent::TodoStatus::Pending as i32,
        "in_progress" | "in-progress" | "inprogress" | "todo_status_in_progress" => {
            agent::TodoStatus::InProgress as i32
        }
        "completed" | "complete" | "todo_status_completed" => agent::TodoStatus::Completed as i32,
        "cancelled" | "canceled" | "todo_status_cancelled" => agent::TodoStatus::Cancelled as i32,
        _ => return Err(format!("unsupported todo status {}", quoted(raw))),
    })
}

/// Go's `TodoStatusFromValue`.
pub fn status_from_value(value: Option<&Value>) -> Result<i32, String> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(number)) => Ok(float_to_i32(number.as_f64().unwrap_or_default())),
        Some(Value::String(text)) => status_from_string(text),
        Some(_) => Err("unsupported todo status type".into()),
    }
}

fn decode_items(value: Option<&Value>) -> Result<Vec<agent::TodoItem>, String> {
    let Some(Value::Array(items)) = value else {
        return Ok(Vec::new());
    };
    let mut todos = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(item) = item else {
            return Err("todo item must be an object".into());
        };
        todos.push(agent::TodoItem {
            id: string_value(by_alias(item, &["id"])),
            content: string_value(by_alias(item, &["content"])),
            status: status_from_value(by_alias(item, &["status"]))?,
            created_at: int64_value(by_alias(item, &["created_at", "createdAt"])),
            updated_at: int64_value(by_alias(item, &["updated_at", "updatedAt"])),
            dependencies: string_list(by_alias(item, &["dependencies"])),
        });
    }
    Ok(todos)
}

/// What `TodoWrite` carries, and whether `merge` was written at all.
pub fn decode_update_todos(raw: &str) -> Result<(agent::UpdateTodosArgs, bool), String> {
    let payload = decode_object(raw)?;
    let todos = decode_items(by_alias(&payload, &["todos"]))?;
    let merge = by_alias(&payload, &["merge"]);
    Ok((
        agent::UpdateTodosArgs {
            todos,
            merge: bool_value(merge),
        },
        merge.is_some(),
    ))
}

/// What `ReadTodos` carries.
pub fn decode_read_todos(raw: &str) -> Result<agent::ReadTodosArgs, String> {
    let payload = decode_object(raw)?;
    let mut statuses = Vec::new();
    if let Some(Value::Array(items)) = by_alias(&payload, &["status_filter", "statusFilter"]) {
        for item in items {
            let status = status_from_value(Some(item))?;
            if status != 0 {
                statuses.push(status);
            }
        }
    }
    Ok(agent::ReadTodosArgs {
        status_filter: statuses,
        id_filter: string_list(by_alias(&payload, &["id_filter", "idFilter"])),
    })
}
