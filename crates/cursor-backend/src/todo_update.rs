//! What a TodoWrite call leads to: the list it leaves behind, or the reason
//! it was turned down.
//!
//! A call either merges its items into the list by id, or replaces the list.
//! When the call does not say which, a replacement that would drop an open
//! item, or an item with no content, is read as a merge.

use std::collections::{HashMap, HashSet};

use cursor_proto::agent::v1::{TodoItem, TodoStatus};

/// Why a replacement that leaves out open items is refused.
const UNSAFE_REPLACE: &str = "todo update rejected: merge=false may only omit completed or cancelled todos; use merge=true for incremental updates or include every active todo";

/// What the call came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The list as it now stands, and whether it was merged.
    Success { todos: Vec<TodoItem>, merged: bool },
    /// The message the model is shown.
    Error(String),
}

fn is_finished(status: i32) -> bool {
    status == i32::from(TodoStatus::Completed) || status == i32::from(TodoStatus::Cancelled)
}

/// The ids of open todos the replacement leaves out, in order.
pub fn missing_active_ids(existing: &[TodoItem], replacement: &[TodoItem]) -> Vec<String> {
    let open: HashSet<&str> = existing
        .iter()
        .filter(|item| !is_finished(item.status))
        .map(|item| item.id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    let kept: HashSet<&str> = replacement.iter().map(|item| item.id.trim()).collect();
    let mut missing: Vec<String> = open
        .into_iter()
        .filter(|id| !kept.contains(id))
        .map(str::to_owned)
        .collect();
    missing.sort();
    missing
}

/// The message for a replacement that leaves out open items.
pub fn unsafe_replace_error(missing: &[String]) -> String {
    if missing.is_empty() {
        UNSAFE_REPLACE.to_owned()
    } else {
        format!(
            "{UNSAFE_REPLACE}; missing active todo ids: {}",
            missing.join(", ")
        )
    }
}

/// Whether the call is a merge. `merge_set` says the model chose.
pub fn should_merge(
    existing: &[TodoItem],
    todos: &[TodoItem],
    merge: bool,
    merge_set: bool,
) -> bool {
    if merge {
        return true;
    }
    if merge_set || existing.is_empty() {
        return false;
    }
    !missing_active_ids(existing, todos).is_empty()
        || todos.iter().any(|item| item.content.trim().is_empty())
}

fn pending_if_unset(status: i32) -> i32 {
    if status == 0 {
        TodoStatus::Pending.into()
    } else {
        status
    }
}

/// Trim the items and give them a status and times where they have none.
fn normalize(items: &[TodoItem], now: i64, validate: bool) -> Result<Vec<TodoItem>, String> {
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
        next.status = pending_if_unset(next.status);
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

/// Update the list by id, and add what is new.
fn merge(existing: &[TodoItem], updates: &[TodoItem], now: i64) -> Result<Vec<TodoItem>, String> {
    let mut result = normalize(existing, now, false)?;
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
            let current = &result[index];
            let mut next = current.clone();
            next.id = id.to_owned();
            if !content.is_empty() {
                next.content = content.to_owned();
            }
            if update.status != 0 {
                next.status = update.status;
            }
            if !update.dependencies.is_empty() {
                next.dependencies = update.dependencies.clone();
            }
            if next.content.is_empty() {
                return Err("todo content is required".into());
            }
            // The list was normalized, so it already has a status and a start.
            next.updated_at = now;
            result[index] = next;
            continue;
        }
        let mut next = update.clone();
        next.id = id.to_owned();
        next.content = content.to_owned();
        if next.content.is_empty() {
            return Err("todo content is required for new todo".into());
        }
        next.status = pending_if_unset(next.status);
        if next.created_at <= 0 {
            next.created_at = now;
        }
        if next.updated_at <= 0 {
            next.updated_at = next.created_at;
        }
        by_id.insert(id.to_owned(), result.len());
        result.push(next);
    }
    Ok(result)
}

/// Decide what a TodoWrite call does to the list. `now` is in milliseconds.
pub fn decide(
    existing: &[TodoItem],
    todos: &[TodoItem],
    merge_flag: bool,
    merge_set: bool,
    now: i64,
) -> Outcome {
    let merged = should_merge(existing, todos, merge_flag, merge_set);
    let next = if merged {
        merge(existing, todos, now)
    } else {
        normalize(todos, now, true)
    };
    let next = match next {
        Ok(next) => next,
        Err(message) => return Outcome::Error(message),
    };
    if !merged {
        let missing = missing_active_ids(existing, &next);
        if !missing.is_empty() {
            return Outcome::Error(unsafe_replace_error(&missing));
        }
    }
    Outcome::Success {
        todos: next,
        merged,
    }
}
