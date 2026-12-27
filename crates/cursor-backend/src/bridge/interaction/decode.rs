//! Reads the arguments of the interaction tools. Most of them go straight into
//! a protocol message, so a wrongly typed field fails the call.

use cursor_proto::agent::v1 as agent;
use serde_json::Value;

use crate::bridge::args::{self, Args};
use crate::bridge::external::{list, number, object, text};
use crate::bridge::field;

use agent::pr_management_args::Action;

/// Some JSON there must be, unlike elsewhere; `null` still means none.
fn structure(raw: &str) -> Result<Args, String> {
    if raw.trim().is_empty() {
        return Err("unexpected end of JSON input".into());
    }
    args::decode(raw)
}

fn flag(input: &Args, name: &str) -> Result<bool, String> {
    match field(input, name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("{name} must be a boolean")),
    }
}

fn long(input: &Args, name: &str) -> Result<i64, String> {
    match field(input, name) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value
            .as_i64()
            .ok_or_else(|| format!("{name} must be an integer")),
    }
}

fn optional_text(input: &Args, name: &str) -> Result<Option<String>, String> {
    match field(input, name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text(input, name).map(Some),
    }
}

fn strings(input: &Args, name: &str) -> Result<Vec<String>, String> {
    list(input, name)?
        .iter()
        .map(|item| match item {
            Value::Null => Ok(String::new()),
            Value::String(text) => Ok(text.clone()),
            _ => Err(format!("{name} must hold strings")),
        })
        .collect()
}

/// The objects of an array field; a `null` among them is an empty one.
fn each<T>(
    input: &Args,
    name: &str,
    read: impl Fn(&Args) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    list(input, name)?
        .iter()
        .map(|item| read(&object(item)?))
        .collect()
}

pub(super) fn question(raw: &str) -> Result<agent::AskQuestionArgs, String> {
    let input = structure(raw)?;
    Ok(agent::AskQuestionArgs {
        title: text(&input, "title")?,
        questions: each(&input, "questions", |question| {
            Ok(agent::ask_question_args::Question {
                id: text(question, "id")?,
                prompt: text(question, "prompt")?,
                options: each(question, "options", |option| {
                    Ok(agent::ask_question_args::Option {
                        id: text(option, "id")?,
                        label: text(option, "label")?,
                    })
                })?,
                allow_multiple: flag(question, "allow_multiple")?,
                prompt_markdown: optional_text(question, "prompt_markdown")?,
            })
        })?,
        run_async: flag(&input, "run_async")?,
        async_original_tool_call_id: text(&input, "async_original_tool_call_id")?,
    })
}

pub(super) fn switch_mode(raw: &str) -> Result<agent::SwitchModeArgs, String> {
    let input = structure(raw)?;
    Ok(agent::SwitchModeArgs {
        target_mode_id: text(&input, "target_mode_id")?,
        explanation: optional_text(&input, "explanation")?,
        tool_call_id: text(&input, "tool_call_id")?,
    })
}

/// `query` is what Claude Code calls it.
pub(super) fn search_term(raw: &str) -> Result<String, String> {
    let input = args::decode(raw)?;
    Ok(args::string(&input, &["search_term", "query"])
        .trim()
        .to_string())
}

pub(super) fn url(raw: &str) -> Result<String, String> {
    text(&structure(raw)?, "url")
}

/// A plan in the protocol's own shape, or failing that the looser shape models
/// write: statuses by name, and keys in either case convention.
pub(super) fn plan(raw: &str) -> Result<agent::CreatePlanArgs, String> {
    if raw.trim().is_empty() {
        return Ok(agent::CreatePlanArgs::default());
    }
    let input = args::decode(raw)?;
    exact_plan(&input).or_else(|_| loose_plan(&input))
}

fn exact_todo(item: &Args) -> Result<agent::TodoItem, String> {
    Ok(agent::TodoItem {
        id: text(item, "id")?,
        content: text(item, "content")?,
        status: number(item, "status")?.unwrap_or_default(),
        created_at: long(item, "created_at")?,
        updated_at: long(item, "updated_at")?,
        dependencies: strings(item, "dependencies")?,
    })
}

fn exact_plan(input: &Args) -> Result<agent::CreatePlanArgs, String> {
    Ok(agent::CreatePlanArgs {
        plan: text(input, "plan")?,
        todos: each(input, "todos", exact_todo)?,
        overview: text(input, "overview")?,
        name: text(input, "name")?,
        is_project: flag(input, "is_project")?,
        phases: each(input, "phases", |phase| {
            Ok(agent::Phase {
                name: text(phase, "name")?,
                todos: each(phase, "todos", exact_todo)?,
            })
        })?,
    })
}

/// The value of the first of these keys that is there, null or not.
fn first<'a>(input: &'a Args, keys: &[&str]) -> &'a Value {
    keys.iter()
        .find_map(|key| input.get(*key))
        .unwrap_or(&Value::Null)
}

fn loose_text(input: &Args, key: &str) -> String {
    first(input, &[key])
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn loose_long(input: &Args, keys: &[&str]) -> i64 {
    match first(input, keys) {
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().unwrap_or_default() as i64),
        Value::String(text) => text.trim().parse().unwrap_or_default(),
        _ => 0,
    }
}

fn status(value: &Value) -> Result<i32, String> {
    use agent::TodoStatus as Status;
    let raw = match value {
        Value::Null => return Ok(Status::Unspecified.into()),
        Value::Number(number) => return Ok(number.as_f64().unwrap_or_default() as i32),
        Value::String(raw) => raw,
        Value::Bool(_) => return Err("unsupported todo status type bool".into()),
        Value::Array(_) => return Err("unsupported todo status type []interface {}".into()),
        Value::Object(_) => {
            return Err("unsupported todo status type map[string]interface {}".into());
        }
    };
    let name = raw.trim().to_lowercase();
    if let Ok(numeric) = name.parse::<i32>() {
        return Ok(numeric);
    }
    let status = match name.as_str() {
        "" | "unspecified" | "todo_status_unspecified" => Status::Unspecified,
        "pending" | "todo_status_pending" => Status::Pending,
        "in_progress" | "in-progress" | "inprogress" | "todo_status_in_progress" => {
            Status::InProgress
        }
        "completed" | "complete" | "todo_status_completed" => Status::Completed,
        "cancelled" | "canceled" | "todo_status_cancelled" => Status::Cancelled,
        _ => return Err(format!("unsupported todo status {raw:?}")),
    };
    Ok(status.into())
}

/// The objects of a list in a loose plan, read one at a time so that the first
/// fault in the list is the one reported.
fn entries<T>(
    value: &Value,
    what: &str,
    one: &str,
    read: impl Fn(usize, &Args) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let items = match value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items,
        _ => return Err(format!("{what} must be an array")),
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::Object(object) => read(index, object),
            _ => Err(format!("{one} {index} must be an object")),
        })
        .collect()
}

fn loose_todos(value: &Value) -> Result<Vec<agent::TodoItem>, String> {
    entries(value, "todos", "todo", |index, item| {
        let trimmed = |key| loose_text(item, key).trim().to_string();
        Ok(agent::TodoItem {
            status: status(first(item, &["status"]))
                .map_err(|e| format!("todo {index} status: {e}"))?,
            id: trimmed("id"),
            content: trimmed("content"),
            created_at: loose_long(item, &["created_at", "createdAt"]),
            updated_at: loose_long(item, &["updated_at", "updatedAt"]),
            dependencies: args::strings(item, &["dependencies"]),
        })
    })
}

fn loose_plan(input: &Args) -> Result<agent::CreatePlanArgs, String> {
    let todos = loose_todos(first(input, &["todos"])).map_err(|e| format!("decode todos: {e}"))?;
    let phases = entries(
        first(input, &["phases"]),
        "phases",
        "phase",
        |index, phase| {
            Ok(agent::Phase {
                name: loose_text(phase, "name").trim().to_string(),
                todos: loose_todos(first(phase, &["todos"]))
                    .map_err(|e| format!("phase {index} todos: {e}"))?,
            })
        },
    )
    .map_err(|e| format!("decode phases: {e}"))?;
    let is_project = match first(input, &["is_project", "isProject"]) {
        Value::Bool(flag) => *flag,
        Value::String(text) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    };
    Ok(agent::CreatePlanArgs {
        plan: loose_text(input, "plan"),
        overview: loose_text(input, "overview"),
        name: loose_text(input, "name").trim().to_string(),
        is_project,
        todos,
        phases,
    })
}

/// What the pull request tools take, several names also in camel case.
struct PullRequest(Args);

impl PullRequest {
    /// Every known field is type checked, used by the action or not.
    fn read(raw: &str) -> Result<Self, String> {
        let input = structure(raw)?;
        for name in [
            "title",
            "body",
            "base_branch",
            "baseBranch",
            "branch_name",
            "branchName",
            "repo_url",
            "repoUrl",
            "pr_url",
            "prUrl",
        ] {
            text(&input, name)?;
        }
        flag(&input, "draft")?;
        for name in ["add_labels", "addLabels", "remove_labels", "removeLabels"] {
            strings(&input, name)?;
        }
        Ok(Self(input))
    }

    /// The first of the two spellings that says something.
    fn either(&self, snake: &str, camel: &str) -> String {
        [snake, camel]
            .into_iter()
            .map(|name| text(&self.0, name).unwrap_or_default())
            .map(|value| value.trim().to_string())
            .find(|value| !value.is_empty())
            .unwrap_or_default()
    }

    fn one(&self, name: &str) -> String {
        self.either(name, name)
    }

    fn labels(&self, snake: &str, camel: &str) -> Vec<String> {
        [snake, camel]
            .into_iter()
            .map(|name| strings(&self.0, name).unwrap_or_default())
            .find(|labels| !labels.is_empty())
            .unwrap_or_default()
    }
}

fn some(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

pub(super) fn create_pr(raw: &str) -> Result<Action, String> {
    let input = PullRequest::read(raw)?;
    Ok(Action::CreatePr(agent::CreatePrAction {
        title: input.one("title"),
        body: input.one("body"),
        base_branch: some(input.either("base_branch", "baseBranch")),
        draft: flag(&input.0, "draft")?.then_some(true),
        branch_name: input.either("branch_name", "branchName"),
        add_labels: input.labels("add_labels", "addLabels"),
        repo_url: some(input.either("repo_url", "repoUrl")),
        ..Default::default()
    }))
}

pub(super) fn update_pr(raw: &str) -> Result<Action, String> {
    let input = PullRequest::read(raw)?;
    Ok(Action::UpdatePr(agent::UpdatePrAction {
        pr_url: some(input.either("pr_url", "prUrl")),
        title: some(input.one("title")),
        body: some(input.one("body")),
        base_branch: some(input.either("base_branch", "baseBranch")),
        branch_name: some(input.either("branch_name", "branchName")),
        add_labels: input.labels("add_labels", "addLabels"),
        remove_labels: input.labels("remove_labels", "removeLabels"),
        repo_url: some(input.either("repo_url", "repoUrl")),
        ..Default::default()
    }))
}
