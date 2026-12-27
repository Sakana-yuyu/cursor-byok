//! The pure parts of the `PatchEdit` tool (Go `patch_edit_tool.go`): reading
//! its arguments, working out the edit, and what is kept of the result.

use cursor_proto::agent::v1::{
    EditResult, EditSuccess, ExecClientControlMessage, ReadResult, edit_result,
    exec_client_control_message, read_result, read_success,
};
use serde_json::{Map, Value, json};

use crate::edit_diff::compute_edit_diff;
use crate::edit_results::{
    decode_read_data_as_editable_text, edit_result_without_path, normalize_line_endings_to_lf,
    summarize_edit_result_without_path,
};
use crate::model::go_json;
use crate::path_resolution::is_absolute_tool_path;

pub const TOOL_NAME: &str = "PatchEdit";
/// How much of a diff history keeps.
pub const REPLAY_LIMIT: usize = 4 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub path: String,
    pub old_string: String,
    pub new_string: String,
    pub new_string_set: bool,
    pub replace_all: bool,
    pub replace_all_set: bool,
}

/// The first of `keys` that is present: whether it was, and its text.
fn string_any(args: &Map<String, Value>, keys: &[&str]) -> (String, bool, bool) {
    for key in keys {
        match args.get(*key) {
            None => {}
            Some(Value::String(text)) => return (text.clone(), true, true),
            Some(_) => return (String::new(), true, false),
        }
    }
    (String::new(), false, false)
}

fn bool_any(args: &Map<String, Value>, keys: &[&str]) -> (bool, bool, bool) {
    for key in keys {
        match args.get(*key) {
            None => {}
            Some(Value::Bool(flag)) => return (*flag, true, true),
            Some(_) => return (false, true, false),
        }
    }
    (false, false, false)
}

fn object(raw: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(Value::Null) => Ok(Map::new()),
        Ok(other) => Err(format!(
            "json: cannot unmarshal {} into Go value of type map[string]interface {{}}",
            match other {
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                _ => "array",
            }
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// Read the arguments. The arguments read so far come back with the error.
pub fn decode_args(raw: &str) -> (Args, Result<(), String>) {
    let map = match object(raw) {
        Ok(map) => map,
        Err(error) => {
            return (
                Args::default(),
                Err(format!("decode PatchEdit args failed: {error}")),
            );
        }
    };
    let (path, path_found, path_valid) =
        string_any(&map, &["path", "file_path", "Path", "FilePath"]);
    let (old, old_found, old_valid) = string_any(&map, &["old_string", "oldString", "OldString"]);
    let (new, new_found, new_valid) = string_any(&map, &["new_string", "newString", "NewString"]);
    let (replace_all, replace_all_found, replace_all_valid) =
        bool_any(&map, &["replace_all", "replaceAll", "ReplaceAll"]);
    let args = Args {
        path,
        old_string: old.clone(),
        new_string: new,
        new_string_set: new_found,
        replace_all,
        replace_all_set: replace_all_found,
    };
    let outcome = if path_found && !path_valid {
        Err("PatchEdit path must be a string")
    } else if args.path.trim().is_empty() {
        Err("PatchEdit path is required")
    } else if !is_absolute_tool_path(&args.path) {
        Err("PatchEdit path must be absolute")
    } else if old_found && !old_valid {
        Err("PatchEdit old_string must be a string")
    } else if !old_found || old.is_empty() {
        Err("PatchEdit old_string is required")
    } else if new_found && !new_valid {
        Err("PatchEdit new_string must be a string")
    } else if !new_found {
        Err("PatchEdit new_string is required")
    } else if replace_all_found && !replace_all_valid {
        Err("PatchEdit replace_all must be a boolean")
    } else {
        Ok(())
    };
    (args, outcome.map_err(str::to_owned))
}

/// Go's `patchEditArgs.MarshalJSON`.
pub fn args_json(args: &Args) -> String {
    let mut payload = json!({
        "path": args.path.trim(),
        "old_string": args.old_string,
        "new_string": args.new_string,
    });
    if args.replace_all_set || args.replace_all {
        payload["replace_all"] = Value::Bool(args.replace_all);
    }
    go_json::encode(&payload)
}

/// Go's `patchEditArgs.UnmarshalJSON`, for the saved payload.
pub fn unmarshal_args(raw: &str) -> Result<Args, String> {
    let map = object(raw)?;
    let (path, found, valid) = string_any(&map, &["path", "file_path", "Path", "FilePath"]);
    if found && !valid {
        return Err("PatchEdit path must be a string".into());
    }
    let (old, found, valid) = string_any(&map, &["old_string", "oldString", "OldString"]);
    if found && !valid {
        return Err("PatchEdit old_string must be a string".into());
    }
    let (new, new_found, valid) = string_any(&map, &["new_string", "newString", "NewString"]);
    if new_found && !valid {
        return Err("PatchEdit new_string must be a string".into());
    }
    let (replace_all, set, valid) = bool_any(&map, &["replace_all", "replaceAll", "ReplaceAll"]);
    if set && !valid {
        return Err("PatchEdit replace_all must be a boolean".into());
    }
    Ok(Args {
        path,
        old_string: old,
        new_string: new,
        new_string_set: new_found,
        replace_all,
        replace_all_set: set,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Computation {
    pub before_content: String,
    pub after_content: String,
    pub diff_string: String,
    pub lines_added: i32,
    pub lines_removed: i32,
    pub message: String,
}

/// The edit `args` make to `before_content`.
pub fn compute(args: &Args, before_content: &str) -> Result<Computation, String> {
    let occurrences = before_content.matches(args.old_string.as_str()).count();
    if occurrences == 0 {
        return Err("PatchEdit old_string not found".into());
    }
    if occurrences > 1 && !args.replace_all {
        return Err(format!(
            "PatchEdit old_string is not unique; found {occurrences} occurrences"
        ));
    }
    let after = if args.replace_all {
        before_content.replace(args.old_string.as_str(), &args.new_string)
    } else {
        before_content.replacen(args.old_string.as_str(), &args.new_string, 1)
    };
    let (diff_string, lines_added, lines_removed) = compute_edit_diff(before_content, &after);
    Ok(Computation {
        before_content: before_content.to_owned(),
        after_content: after,
        diff_string,
        lines_added,
        lines_removed,
        message: "PatchEdit applied".into(),
    })
}

/// The whole text of a read to edit, or why there is none: the error is
/// empty where the read was not a success at all.
pub fn extract_complete_read_content(result: Option<&ReadResult>) -> (String, bool, String) {
    let Some(read_result::Result::Success(success)) = result.and_then(|r| r.result.as_ref()) else {
        return (String::new(), false, String::new());
    };
    if success.truncated {
        return (
            String::new(),
            false,
            "patch edit requires a complete Read result, but the file content was truncated".into(),
        );
    }
    match &success.output {
        Some(read_success::Output::Content(content)) => {
            return (normalize_line_endings_to_lf(content), true, String::new());
        }
        Some(read_success::Output::Data(data)) => {
            return match decode_read_data_as_editable_text(data) {
                Ok(text) => (normalize_line_endings_to_lf(&text), true, String::new()),
                Err(error) => (
                    String::new(),
                    false,
                    format!("patch edit requires editable text content, but {error}"),
                ),
            };
        }
        _ => {}
    }
    if success.output_blob_id.is_some() {
        return (
            String::new(),
            false,
            "patch edit requires inline file content, but Read returned only an output blob".into(),
        );
    }
    (
        String::new(),
        false,
        "patch edit requires inline file content, but Read did not include content".into(),
    )
}

/// `existing` and `addition` joined into one note.
pub fn append_message(existing: &str, addition: &str) -> String {
    let (existing, addition) = (existing.trim(), addition.trim());
    match (existing.is_empty(), addition.is_empty()) {
        (true, _) => addition.to_owned(),
        (_, true) => existing.to_owned(),
        _ => format!("{existing}; {addition}"),
    }
}

/// Edits to the same path wait in one line.
pub fn queue_key(path: &str) -> String {
    path.trim().to_owned()
}

fn first_non_empty(first: &str, second: &str) -> String {
    let first = first.trim();
    if first.is_empty() {
        second.trim().to_owned()
    } else {
        first.to_owned()
    }
}

/// What the model reads of the result: the path of a success, else the
/// reason.
pub fn summarize_result(path: &str, result: Option<&EditResult>) -> String {
    let Some(edit_result::Result::Success(success)) = result.and_then(|r| r.result.as_ref()) else {
        return summarize_edit_result_without_path(result);
    };
    go_json::encode(&json!({"success": {"path": first_non_empty(&success.path, path)}}))
}

/// What history keeps of the result.
pub fn compact_history_result(path: &str, result: Option<&EditResult>) -> Option<EditResult> {
    let Some(edit_result::Result::Success(success)) = result.and_then(|r| r.result.as_ref()) else {
        return edit_result_without_path(result);
    };
    Some(EditResult {
        result: Some(edit_result::Result::Success(EditSuccess {
            path: first_non_empty(&success.path, path),
            ..Default::default()
        })),
    })
}

/// A diff cut to what history keeps.
pub fn bounded_diff_string(diff: &str) -> String {
    crate::tool_result_replay::truncate_text(TOOL_NAME, diff, REPLAY_LIMIT)
}

/// Why the editor's control channel ended a PatchEdit step.
pub fn hidden_control_error(message: Option<&ExecClientControlMessage>) -> String {
    use exec_client_control_message::Message as M;
    let Some(message) = message else {
        return "patch edit operation failed".into();
    };
    match &message.message {
        Some(M::Throw(item)) => {
            let error = item.error.trim();
            if error.is_empty() {
                "patch edit operation failed".into()
            } else {
                error.to_owned()
            }
        }
        Some(M::StreamClose(_)) => "patch edit operation closed unexpectedly".into(),
        _ => "patch edit operation failed".into(),
    }
}
