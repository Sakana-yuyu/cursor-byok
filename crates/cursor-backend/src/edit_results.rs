//! The result an edit reports and how the editor's answers become one
//! (Go `edit_result_helpers.go`), with the line-ending rules edits keep.

use cursor_proto::agent::v1::{
    EditArgs, EditError, EditFileNotFound, EditReadPermissionDenied, EditRejected, EditResult,
    EditSuccess, EditToolCall, EditWritePermissionDenied, ExecClientControlMessage, ReadResult,
    ToolCall, WriteResult, edit_result, exec_client_control_message, read_result, read_success,
    tool_call, write_result,
};

/// Read data larger than this is not taken as text to edit.
pub const READ_BINARY_CONTENT_LIMIT: usize = 32 * 1024;

/// Go `stringPtr`: the trimmed text, or nothing if it is blank.
fn string_ptr(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_string()
}

// ------------------------------------------------------------ line endings

/// Content with every line break as `\n`, and where each character of it
/// began in the original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedContent {
    pub text: String,
    pub original_offsets: Vec<usize>,
}

/// `\r\n` and lone `\r` become `\n`; the offsets are byte positions.
pub fn normalize_edit_content_line_endings(content: &str) -> NormalizedContent {
    let bytes = content.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut offsets = Vec::with_capacity(bytes.len() + 1);
    offsets.push(0);
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            out.push(b'\n');
            index += 2;
        } else if bytes[index] == b'\r' {
            out.push(b'\n');
            index += 1;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
        offsets.push(index);
    }
    NormalizedContent {
        text: String::from_utf8_lossy(&out).into_owned(),
        original_offsets: offsets,
    }
}

pub fn normalize_line_endings_to_lf(value: &str) -> String {
    if !value.contains(['\r', '\n']) {
        return value.to_string();
    }
    value.replace("\r\n", "\n").replace('\r', "\n")
}

/// The line ending most of the content uses; a tie goes to the one that came
/// first, and content with none gives `fallback` (`\n` if that is empty).
pub fn dominant_line_ending(content: &str, fallback: &str) -> String {
    let fallback = if fallback.is_empty() { "\n" } else { fallback };
    let bytes = content.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0usize, 0usize, 0usize);
    let mut first = "";
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            crlf += 1;
            if first.is_empty() {
                first = "\r\n";
            }
            index += 2;
        } else if bytes[index] == b'\r' {
            cr += 1;
            if first.is_empty() {
                first = "\r";
            }
            index += 1;
        } else {
            if bytes[index] == b'\n' {
                lf += 1;
                if first.is_empty() {
                    first = "\n";
                }
            }
            index += 1;
        }
    }
    let candidates = [("\r\n", crlf), ("\n", lf), ("\r", cr)];
    let (mut best, mut best_count) = ("", 0);
    for (name, count) in candidates {
        if count > best_count {
            best = name;
            best_count = count;
        }
    }
    if best_count == 0 {
        return fallback.to_string();
    }
    for (name, count) in candidates {
        if count == best_count && name == first {
            return name.to_string();
        }
    }
    best.to_string()
}

pub fn detect_preferred_file_line_ending(content: &str) -> String {
    dominant_line_ending(content, "\n")
}

/// The line ending inside a match, or `default` if it has none.
pub fn preferred_match_line_ending(
    content: &str,
    start: usize,
    end: usize,
    default: &str,
) -> String {
    dominant_line_ending(&content[start..end], default)
}

/// A replacement with its line breaks written the way the file writes them.
pub fn normalize_replacement_line_endings(new_string: &str, line_ending: &str) -> String {
    if !new_string.contains(['\r', '\n']) {
        return new_string.to_string();
    }
    let normalized = normalize_line_endings_to_lf(new_string);
    match line_ending {
        "\r\n" => normalized.replace('\n', "\r\n"),
        "\r" => normalized.replace('\n', "\r"),
        _ => normalized,
    }
}

/// Lines in a piece of a diff: each `\n`, and a last unfinished line.
pub fn count_changed_lines(text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut count = text.matches('\n').count() as i32;
    if !text.ends_with('\n') {
        count += 1;
    }
    count
}

// ----------------------------------------------------------------- results

/// What an edit changed, before it is made into a result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditPayload {
    pub before_content: String,
    pub after_content: String,
    pub diff_string: String,
    pub lines_added: i32,
    pub lines_removed: i32,
    pub message: String,
}

pub fn build_completed_edit_tool_call(path: &str, result: EditResult) -> ToolCall {
    ToolCall {
        tool: Some(tool_call::Tool::EditToolCall(EditToolCall {
            args: Some(EditArgs {
                path: path.trim().to_string(),
                ..Default::default()
            }),
            result: Some(result),
        })),
        ..Default::default()
    }
}

pub fn build_successful_edit_result(
    path: &str,
    before_content: &str,
    after_content: &str,
    diff_string: &str,
    lines_added: i32,
    lines_removed: i32,
    message: &str,
) -> EditResult {
    let keep = string_ptr;
    EditResult {
        result: Some(edit_result::Result::Success(EditSuccess {
            path: path.trim().to_string(),
            after_full_file_content: after_content.to_string(),
            before_full_file_content: keep(before_content),
            diff_string: keep(diff_string),
            lines_added: (lines_added != 0).then_some(lines_added),
            lines_removed: (lines_removed != 0).then_some(lines_removed),
            message: keep(message),
        })),
    }
}

/// The result once the file has been read back: the diff is made again only
/// if what is on disk differs from what was planned.
pub fn build_final_edit_success_result(
    path: &str,
    after_content: &str,
    payload: &EditPayload,
) -> EditResult {
    let (mut diff, mut added, mut removed) = (
        payload.diff_string.clone(),
        payload.lines_added,
        payload.lines_removed,
    );
    if after_content != payload.after_content {
        (diff, added, removed) =
            crate::edit_diff::compute_edit_diff(&payload.before_content, after_content);
    }
    build_successful_edit_result(
        path,
        &payload.before_content,
        after_content,
        &diff,
        added,
        removed,
        &payload.message,
    )
}

pub fn build_edit_error_result(path: &str, error_message: &str) -> EditResult {
    let error = error_message.trim().to_string();
    EditResult {
        result: Some(edit_result::Result::Error(EditError {
            path: path.trim().to_string(),
            error: error.clone(),
            model_visible_error: string_ptr(&error),
        })),
    }
}

/// The text of read data, or why it cannot be edited as text.
pub fn decode_read_data_as_editable_text(data: &[u8]) -> Result<String, String> {
    if data.len() > READ_BINARY_CONTENT_LIMIT {
        return Err(format!(
            "Read returned binary data larger than {READ_BINARY_CONTENT_LIMIT} bytes"
        ));
    }
    String::from_utf8(data.to_vec())
        .map_err(|_| "Read returned binary data that is not valid UTF-8 text".to_string())
}

pub fn build_edit_result_from_read_result(path: &str, result: Option<&ReadResult>) -> EditResult {
    let Some(result) = result else {
        return build_edit_error_result(path, "read result missing");
    };
    use read_result::Result as R;
    match &result.result {
        Some(R::FileNotFound(item)) => EditResult {
            result: Some(edit_result::Result::FileNotFound(EditFileNotFound {
                path: first_non_empty(&[&item.path, path]),
            })),
        },
        Some(R::PermissionDenied(item)) => EditResult {
            result: Some(edit_result::Result::ReadPermissionDenied(
                EditReadPermissionDenied {
                    path: first_non_empty(&[&item.path, path]),
                },
            )),
        },
        Some(R::Rejected(item)) => EditResult {
            result: Some(edit_result::Result::Rejected(EditRejected {
                path: first_non_empty(&[&item.path, path]),
                reason: item.reason.clone(),
            })),
        },
        Some(R::InvalidFile(item)) => {
            build_edit_error_result(&first_non_empty(&[&item.path, path]), &item.reason)
        }
        Some(R::Error(item)) => {
            build_edit_error_result(&first_non_empty(&[&item.path, path]), &item.error)
        }
        Some(R::Success(item)) => build_edit_error_result(
            &first_non_empty(&[&item.path, path]),
            "read result did not include editable text content",
        ),
        None => build_edit_error_result(path, "unknown read result"),
    }
}

pub fn build_edit_result_from_write_result(path: &str, result: Option<&WriteResult>) -> EditResult {
    let Some(result) = result else {
        return build_edit_error_result(path, "write result missing");
    };
    use write_result::Result as W;
    match &result.result {
        Some(W::PermissionDenied(item)) => EditResult {
            result: Some(edit_result::Result::WritePermissionDenied(
                EditWritePermissionDenied {
                    path: first_non_empty(&[&item.path, path]),
                    error: item.error.clone(),
                    ..Default::default()
                },
            )),
        },
        Some(W::Rejected(item)) => EditResult {
            result: Some(edit_result::Result::Rejected(EditRejected {
                path: first_non_empty(&[&item.path, path]),
                reason: item.reason.clone(),
            })),
        },
        Some(W::NoSpace(item)) => {
            build_edit_error_result(&first_non_empty(&[&item.path, path]), "no space left")
        }
        Some(W::Error(item)) => {
            build_edit_error_result(&first_non_empty(&[&item.path, path]), &item.error)
        }
        Some(W::Success(item)) => build_successful_edit_result(
            &first_non_empty(&[&item.path, path]),
            "",
            item.file_content_after_write.as_deref().unwrap_or_default(),
            "",
            0,
            0,
            "",
        ),
        None => build_edit_error_result(path, "unknown write result"),
    }
}

/// The text of a read to edit, with `\n` line breaks; `None` where it is not
/// text or lives in a blob.
pub fn extract_read_content_for_edit(result: &ReadResult) -> Option<String> {
    let Some(read_result::Result::Success(success)) = &result.result else {
        return None;
    };
    match &success.output {
        Some(read_success::Output::Content(content)) => Some(normalize_line_endings_to_lf(content)),
        Some(read_success::Output::Data(data)) => decode_read_data_as_editable_text(data)
            .ok()
            .map(|text| normalize_line_endings_to_lf(&text)),
        None if success.output_blob_id.is_some() => None,
        None => Some(String::new()),
    }
}

/// What the model is shown of an edit result, with the path.
pub fn summarize_edit_result(result: Option<&EditResult>) -> String {
    summarize(result, true)
}

/// The same without the path.
pub fn summarize_edit_result_without_path(result: Option<&EditResult>) -> String {
    summarize(result, false)
}

fn summarize(result: Option<&EditResult>, with_path: bool) -> String {
    use edit_result::Result as E;
    let Some(result) = result else {
        return "edit result missing".into();
    };
    match &result.result {
        Some(E::Success(item)) => item.after_full_file_content.clone(),
        Some(E::FileNotFound(item)) if with_path => format!("file not found: {}", item.path),
        Some(E::FileNotFound(_)) => "file not found".into(),
        Some(E::ReadPermissionDenied(item)) if with_path => {
            format!("permission denied: {}", item.path)
        }
        Some(E::ReadPermissionDenied(_)) => "permission denied".into(),
        Some(E::WritePermissionDenied(item)) => item.error.clone(),
        Some(E::Rejected(item)) => item.reason.clone(),
        Some(E::Error(item)) => item.error.clone(),
        None => "unknown edit result".into(),
    }
}

/// The result with the path left out of it.
pub fn edit_result_without_path(result: Option<&EditResult>) -> Option<EditResult> {
    use edit_result::Result as E;
    let result = result?;
    let inner = match &result.result {
        Some(E::Success(item)) => E::Success(EditSuccess {
            after_full_file_content: item.after_full_file_content.clone(),
            before_full_file_content: item.before_full_file_content.clone(),
            diff_string: item.diff_string.clone(),
            lines_added: item.lines_added,
            lines_removed: item.lines_removed,
            message: item.message.clone(),
            ..Default::default()
        }),
        Some(E::FileNotFound(_)) => E::FileNotFound(EditFileNotFound::default()),
        Some(E::ReadPermissionDenied(_)) => {
            E::ReadPermissionDenied(EditReadPermissionDenied::default())
        }
        Some(E::WritePermissionDenied(item)) => {
            E::WritePermissionDenied(EditWritePermissionDenied {
                error: item.error.clone(),
                ..Default::default()
            })
        }
        Some(E::Rejected(item)) => E::Rejected(EditRejected {
            reason: item.reason.clone(),
            ..Default::default()
        }),
        Some(E::Error(item)) => E::Error(EditError {
            error: item.error.clone(),
            model_visible_error: item.model_visible_error.clone(),
            ..Default::default()
        }),
        None => return Some(result.clone()),
    };
    Some(EditResult {
        result: Some(inner),
    })
}

/// Why the editor's control channel ended a write.
pub fn hidden_write_control_error(message: Option<&ExecClientControlMessage>) -> String {
    use exec_client_control_message::Message as M;
    let Some(message) = message else {
        return "write operation failed".into();
    };
    match &message.message {
        Some(M::Throw(item)) => {
            let error = item.error.trim();
            if error.is_empty() {
                "write operation failed".into()
            } else {
                error.to_string()
            }
        }
        Some(M::StreamClose(_)) => "write operation closed unexpectedly".into(),
        _ => "write operation failed".into(),
    }
}
