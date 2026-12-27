//! The pure parts of the `Write` tool (Go `write_tool.go`): reading its
//! arguments, and what history keeps of its result.

use cursor_proto::agent::v1::{
    EditArgs, EditResult, EditSuccess, EditToolCall, ToolCall, edit_result, tool_call,
};
use serde_json::{Value, json};

use crate::edit_diff::compute_edit_diff;
use crate::edit_results::{
    build_edit_error_result, build_successful_edit_result, edit_result_without_path,
    summarize_edit_result_without_path,
};
use crate::model::go_json;
use crate::path_resolution::is_absolute_tool_path;

/// How much of a diff history keeps.
pub const REPLAY_LIMIT: usize = 32 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub path: String,
    pub contents: String,
}

/// A string value, trimmed; anything else reads as empty.
fn text(value: Option<&Value>) -> &str {
    match value {
        Some(Value::String(text)) => text.trim(),
        _ => "",
    }
}

fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values.iter().copied().find(|v| !v.is_empty()).unwrap_or("")
}

pub fn decode_args(raw: &str) -> Result<Args, String> {
    let value = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(Value::Null) => Value::Object(Default::default()),
        Ok(other) => {
            let kind = match other {
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                _ => "array",
            };
            return Err(format!(
                "decode write args failed: json: cannot unmarshal {kind} into Go value of type map[string]interface {{}}"
            ));
        }
        Err(error) => return Err(format!("decode write args failed: {error}")),
    };
    let get = |key: &str| text(value.get(key));
    let args = Args {
        path: first_non_empty(&[get("path"), get("file_path")]).to_owned(),
        contents: first_non_empty(&[
            get("contents"),
            get("content"),
            get("stream_content"),
            get("streamContent"),
        ])
        .to_owned(),
    };
    if args.path.trim().is_empty() {
        return Err("write path is required".into());
    }
    if !is_absolute_tool_path(&args.path) {
        return Err("write path must be absolute".into());
    }
    Ok(args)
}

/// Go's `writeOperationArgs.MarshalJSON`.
pub fn args_json(args: &Args) -> String {
    go_json::encode(&json!({"path": args.path.trim(), "contents": args.contents}))
}

/// The result of writing `after_content` over `before_content`.
pub fn build_successful_result(path: &str, before: &str, after: &str) -> EditResult {
    let (diff, added, removed) = compute_edit_diff(before, after);
    build_successful_edit_result(path, before, after, &diff, added, removed, "")
}

/// The finished call shown to the client, carrying the streamed content.
pub fn build_completed_tool_call(
    path: &str,
    stream_content: &str,
    result: Option<EditResult>,
) -> ToolCall {
    ToolCall {
        tool: Some(tool_call::Tool::EditToolCall(EditToolCall {
            args: Some(EditArgs {
                path: path.trim().to_owned(),
                stream_content: (!stream_content.is_empty()).then(|| stream_content.to_owned()),
            }),
            result,
        })),
        ..Default::default()
    }
}

/// The call as history first records it, before any result.
pub fn build_started_history_tool_call(path: &str) -> ToolCall {
    ToolCall {
        tool: Some(tool_call::Tool::EditToolCall(EditToolCall {
            args: Some(EditArgs {
                path: path.trim().to_owned(),
                ..Default::default()
            }),
            result: None,
        })),
        ..Default::default()
    }
}

pub fn build_completed_history_tool_call(path: &str, result: Option<&EditResult>) -> ToolCall {
    let mut call = build_started_history_tool_call(path);
    if let Some(tool_call::Tool::EditToolCall(edit)) = &mut call.tool {
        edit.result = compact_history_result(path, result);
    }
    call
}

fn non_empty_path(first: &str, second: &str) -> String {
    let first = first.trim();
    if first.is_empty() {
        second.trim().to_owned()
    } else {
        first.to_owned()
    }
}

pub fn summarize_history_result(path: &str, result: Option<&EditResult>) -> String {
    let Some(result) = result else {
        return "write result missing".into();
    };
    let Some(edit_result::Result::Success(success)) = &result.result else {
        return summarize_edit_result_without_path(Some(result));
    };
    go_json::encode(&json!({"success": {"path": non_empty_path(&success.path, path)}}))
}

pub fn compact_history_result(path: &str, result: Option<&EditResult>) -> Option<EditResult> {
    let Some(result) = result else {
        return Some(build_edit_error_result("", "write result missing"));
    };
    let Some(edit_result::Result::Success(success)) = &result.result else {
        return edit_result_without_path(Some(result));
    };
    Some(EditResult {
        result: Some(edit_result::Result::Success(EditSuccess {
            path: non_empty_path(&success.path, path),
            ..Default::default()
        })),
    })
}

/// A diff cut to what history keeps.
pub fn bounded_diff_string(diff: &str) -> String {
    crate::tool_result_replay::truncate_text("Write", diff, REPLAY_LIMIT)
}

/// The path a result names, trimmed.
pub fn result_path(result: Option<&EditResult>) -> String {
    use edit_result::Result as R;
    let Some(result) = result else {
        return String::new();
    };
    let path = match &result.result {
        Some(R::Success(item)) => &item.path,
        Some(R::FileNotFound(item)) => &item.path,
        Some(R::ReadPermissionDenied(item)) => &item.path,
        Some(R::WritePermissionDenied(item)) => &item.path,
        Some(R::Rejected(item)) => &item.path,
        Some(R::Error(item)) => &item.path,
        _ => return String::new(),
    };
    path.trim().to_owned()
}
