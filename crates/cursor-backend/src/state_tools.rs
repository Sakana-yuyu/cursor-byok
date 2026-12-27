//! The todo half of Go `state_tools.go` beyond the argument decoding (that
//! half is `todo_args`): the read filters, the tool call and result shapes
//! the client is shown, and the result summaries the model reads. The merge
//! decision itself is `todo_update`; the structured-state projection the
//! list is read from is `checkpoint_projection::project_todos`.

use cursor_proto::agent::v1 as agent;

/// Go `filterTodoItems`: both filters are sets — an item stays when its
/// status is in the status filter (or none was given) and its trimmed id is
/// in the id filter (or none was given). Ids in the filter are trimmed and
/// empty ones dropped; the items come out cloned.
pub fn filter_todo_items(
    items: &[agent::TodoItem],
    statuses: &[i32],
    ids: &[String],
) -> Vec<agent::TodoItem> {
    if items.is_empty() {
        return Vec::new();
    }
    let id_filter: std::collections::HashSet<&str> = ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    items
        .iter()
        .filter(|item| statuses.is_empty() || statuses.contains(&item.status))
        .filter(|item| id_filter.is_empty() || id_filter.contains(item.id.trim()))
        .cloned()
        .collect()
}

/// Go `buildUpdateTodosToolCall`.
pub fn build_update_todos_tool_call(
    args: agent::UpdateTodosArgs,
    result: agent::UpdateTodosResult,
) -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::UpdateTodosToolCall(
            agent::UpdateTodosToolCall {
                args: Some(args),
                result: Some(result),
            },
        )),
        ..Default::default()
    }
}

/// Go `buildUpdateTodosErrorResult`.
pub fn build_update_todos_error_result(message: &str) -> agent::UpdateTodosResult {
    agent::UpdateTodosResult {
        result: Some(agent::update_todos_result::Result::Error(
            agent::UpdateTodosError {
                error: message.trim().to_owned(),
            },
        )),
    }
}

/// The success half of the TodoWrite result (Go builds it inline in
/// `handleTodoWriteToolInvocation`).
pub fn build_update_todos_success_result(
    todos: Vec<agent::TodoItem>,
    was_merge: bool,
) -> agent::UpdateTodosResult {
    agent::UpdateTodosResult {
        result: Some(agent::update_todos_result::Result::Success(
            agent::UpdateTodosSuccess {
                total_count: todos.len() as i32,
                was_merge,
                todos,
            },
        )),
    }
}

/// Go `buildReadTodosToolCall`.
pub fn build_read_todos_tool_call(
    args: agent::ReadTodosArgs,
    result: agent::ReadTodosResult,
) -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::ReadTodosToolCall(
            agent::ReadTodosToolCall {
                args: Some(args),
                result: Some(result),
            },
        )),
        ..Default::default()
    }
}

/// The result shapes of a ReadTodos call (Go builds both inline).
pub fn build_read_todos_result_success(todos: Vec<agent::TodoItem>) -> agent::ReadTodosResult {
    agent::ReadTodosResult {
        result: Some(agent::read_todos_result::Result::Success(
            agent::ReadTodosSuccess {
                total_count: todos.len() as i32,
                todos,
            },
        )),
    }
}

pub fn build_read_todos_error_result(message: &str) -> agent::ReadTodosResult {
    agent::ReadTodosResult {
        result: Some(agent::read_todos_result::Result::Error(
            agent::ReadTodosError {
                error: message.trim().to_owned(),
            },
        )),
    }
}

/// Go `summarizeUpdateTodosResult` — what the model reads back.
pub fn summarize_update_todos_result(result: Option<&agent::UpdateTodosResult>) -> String {
    let Some(result) = result else {
        return "todo update missing".into();
    };
    match result.result.as_ref() {
        Some(agent::update_todos_result::Result::Success(success)) => format!(
            "todo update success count={} merge={}",
            success.total_count, success.was_merge
        ),
        Some(agent::update_todos_result::Result::Error(error)) => error.error.trim().to_owned(),
        None => "todo update finished".into(),
    }
}

/// Go `summarizeReadTodosResult`.
pub fn summarize_read_todos_result(result: Option<&agent::ReadTodosResult>) -> String {
    let Some(result) = result else {
        return "todo read missing".into();
    };
    match result.result.as_ref() {
        Some(agent::read_todos_result::Result::Success(success)) => {
            format!("todo read success count={}", success.total_count)
        }
        Some(agent::read_todos_result::Result::Error(error)) => error.error.trim().to_owned(),
        None => "todo read finished".into(),
    }
}
