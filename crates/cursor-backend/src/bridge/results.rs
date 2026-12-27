//! Turns the client's answer into what the model reads and what the chat shows.

use cursor_proto::agent::v1 as agent;

use agent::exec_client_message::Message as Answer;
use agent::read_result::Result as Read;
use agent::read_tool_result::Result as ReadTool;
use agent::write_result::Result as Write;

use super::PendingExec;
use super::args::{self, Args};

mod agents;
mod conversations;
mod external;
mod mcp;
mod search;
mod shell;

pub use agents::await_outcome;

/// Longest text replayed to the model from one read.
const READ_LIMIT: usize = 64 * 1024;
const BINARY_LIMIT: usize = 32 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Applied {
    /// The tool result as the model will read it.
    pub payload: String,
    /// The finished call, for the client to display, where it has a card.
    pub call: Option<agent::ToolCall>,
    /// Whether the tool is done; if not, more is to come from the client.
    pub terminal: bool,
    /// Live output to pass on to the chat.
    pub output_delta: Option<agent::ShellOutputDeltaUpdate>,
    /// Extra context the client's hooks attached.
    pub hook_contexts: Vec<agent::HookAdditionalContext>,
    /// What a hook the client was asked to run decided.
    pub hook_response: Option<agent::ExecuteHookResponse>,
}

#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum ApplyError {
    #[error("unsupported pending exec kind")]
    UnknownKind,
    #[error("{0}")]
    Missing(&'static str),
}

pub fn apply(
    message: &agent::ExecClientMessage,
    pending: &PendingExec,
) -> Result<Applied, ApplyError> {
    let answer = message.message.as_ref();
    let args = args::decode(&pending.arguments).unwrap_or_default();
    let id = pending.tool_call_id.as_str();
    // With an allowlist on, the client first says whether it will run the tool.
    let allowlist = match answer {
        Some(Answer::ShellAllowlistPrecheckResult(r)) => Some(("shell", r.allowlisted)),
        Some(Answer::McpAllowlistPrecheckResult(r)) => Some(("mcp", r.allowlisted)),
        Some(Answer::WebFetchAllowlistPrecheckResult(r)) => Some(("web_fetch", r.allowlisted)),
        _ => None,
    };
    if let Some((kind, allowed)) = allowlist {
        return Ok(if allowed {
            Applied::default()
        } else {
            denied(kind, &pending.exec_id)
        });
    }
    if pending.kind == "subagent_await" {
        // Nothing to say yet is not an error.
        let Some(Answer::SubagentAwaitResult(result)) = answer else {
            return Ok(Applied::default());
        };
        let (payload, terminal) = agents::awaited(result);
        return Ok(Applied {
            payload,
            terminal,
            ..Default::default()
        });
    }
    if matches!(pending.kind, "execute_hook" | "execute_hook_pre_compact") {
        let Some(Answer::ExecuteHookResult(result)) = answer else {
            return Err(ApplyError::Missing("execute hook result is required"));
        };
        return Ok(Applied {
            payload: external::hook(result.response.as_ref()),
            terminal: true,
            hook_response: result.response.clone(),
            ..Default::default()
        });
    }
    if pending.kind == "shell" {
        let Some(Answer::ShellStream(stream)) = answer else {
            return Err(ApplyError::Missing("shell stream payload is required"));
        };
        return Ok(shell::apply(&args, pending, stream));
    }
    // The answer of the named kind, if that is what came back.
    macro_rules! answered {
        ($variant:ident) => {
            match answer {
                Some(Answer::$variant(result)) => Some(result),
                _ => None,
            }
        };
    }
    let (payload, tool) = match pending.kind {
        "read" => {
            // Sensitive paths come back redacted, in the same shape.
            let result = match answer {
                Some(Answer::ReadResult(r) | Answer::RedactedReadResult(r)) => Some(unix_lines(r)),
                _ => None,
            };
            with_card(read(&args, result))
        }
        "write" => with_card(write(&args, answered!(WriteResult))),
        "delete" => with_card(delete(&args, id, answered!(DeleteResult).cloned())),
        "diagnostics" => with_card(lints(&args, answered!(DiagnosticsResult))),
        "canvas_diagnostics" => (canvas(answered!(CanvasDiagnosticsResult)), None),
        "fetch" => {
            let result =
                answered!(FetchResult).ok_or(ApplyError::Missing("fetch result is required"))?;
            with_card(fetch(&args, id, result))
        }
        "record_screen" => {
            let result = answered!(RecordScreenResult)
                .ok_or(ApplyError::Missing("record screen result is required"))?;
            with_card(record_screen(&args, id, result))
        }
        "write_shell_stdin" => {
            let result = answered!(WriteShellStdinResult)
                .ok_or(ApplyError::Missing("write shell stdin result is required"))?;
            with_card(shell_input(&args, result))
        }
        "force_background_shell" => {
            let result = answered!(ForceBackgroundShellResult).ok_or(ApplyError::Missing(
                "force background shell result is required",
            ))?;
            (force_background(result), None)
        }
        "glob" => with_card(search::glob(&args, answered!(GrepResult))),
        "grep" => with_card(search::grep(&args, id, answered!(GrepResult))),
        "ls" => with_card(search::ls(&args, id, answered!(LsResult))),
        "mcp" => with_card(mcp::call(&pending.arguments, id, answered!(McpResult))),
        "list_mcp_resources" => with_card(mcp::list(&args, answered!(ListMcpResourcesExecResult))),
        "read_mcp_resource" => with_card(mcp::read(&args, answered!(ReadMcpResourceExecResult))),
        "mcp_state" => with_card(mcp::state(&args, id, answered!(McpStateExecResult))),
        "conversation_search" => with_card(conversations::apply(
            &args,
            id,
            answered!(ConversationSearchResult),
        )),
        "subagent" => with_card(agents::finished(&args, id, answered!(SubagentResult))),
        "force_background_subagent" => {
            let result = answered!(ForceBackgroundSubagentResult).ok_or(ApplyError::Missing(
                "force background subagent result is required",
            ))?;
            (agents::moved_to_background(result), None)
        }
        // The chat has no card for a diff; the model alone reads it.
        "git_diff" => (external::diff(answered!(GitDiffResponse)), None),
        "computer_use" => {
            let result = answered!(ComputerUseResult)
                .ok_or(ApplyError::Missing("computer use result is required"))?;
            let call = agent::ComputerUseToolCall {
                args: Some(agent::ComputerUseArgs {
                    tool_call_id: id.into(),
                    ..Default::default()
                }),
                result: Some(result.clone()),
            };
            (
                external::computer(result),
                Some(Card::ComputerUseToolCall(call)),
            )
        }
        _ => return Err(ApplyError::UnknownKind),
    };
    Ok(Applied {
        payload,
        call: tool.map(tool_call),
        terminal: true,
        ..Default::default()
    })
}

/// A transport message about a call, as opposed to its result.
pub fn control(
    message: &agent::ExecClientControlMessage,
    pending: &PendingExec,
) -> Result<Applied, ApplyError> {
    use agent::exec_client_control_message::Message as Control;

    let (payload, terminal) = match &message.message {
        // Most tools close the stream before their result arrives.
        Some(Control::StreamClose(close)) if pending.kind == "shell" => {
            (format!("exec stream closed: id={}", close.id), false)
        }
        Some(Control::StreamClose(_)) => (String::new(), false),
        Some(Control::Throw(thrown)) => (format!("exec throw: {}", thrown.error.trim()), true),
        Some(Control::Heartbeat(_)) => ("exec heartbeat".into(), false),
        None => {
            return Err(ApplyError::Missing(
                "unsupported exec client control payload",
            ));
        }
    };
    Ok(Applied {
        payload,
        terminal,
        ..Default::default()
    })
}

fn denied(kind: &str, exec_id: &str) -> Applied {
    let detail = serde_json::Value::from(format!(
        "tool execution denied by client allowlist (exec_kind={kind}, exec_id={exec_id})"
    ));
    Applied {
        payload: format!(
            r#"{{"status":"denied","detail":{detail},"exec_kind":"{kind}","allowlisted":false}}"#
        ),
        terminal: true,
        ..Default::default()
    }
}

fn tool_call(tool: Card) -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(tool),
        ..Default::default()
    }
}

type Card = agent::tool_call::Tool;

fn with_card((payload, card): (String, Card)) -> (String, Option<Card>) {
    (payload, Some(card))
}

fn path(args: &Args) -> String {
    args::string(args, &["path", "file_path", "filePath"])
        .trim()
        .to_string()
}

fn unix_lines(result: &agent::ReadResult) -> agent::ReadResult {
    let mut result = result.clone();
    if let Some(Read::Success(success)) = &mut result.result
        && let Some(agent::read_success::Output::Content(content)) = &mut success.output
        && content.contains('\r')
    {
        *content = content.replace("\r\n", "\n").replace('\r', "\n");
        let lines = content.matches('\n').count() + usize::from(!content.ends_with('\n'));
        success.total_lines = i32::try_from(lines).unwrap_or(i32::MAX);
    }
    result
}

/// The longest prefix of at most `limit` bytes that is whole characters.
fn prefix(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Cuts to `limit` bytes, saying so within the same budget.
pub(super) fn truncate(tool: &str, text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let original = text.len();
    let note = |shown: usize| {
        format!(
            "\n\n[truncated: {tool} result exceeded {limit} bytes; showing {shown} of {original} bytes]"
        )
    };
    let mut notice = note(limit);
    loop {
        let Some(keep) = limit.checked_sub(notice.len()).filter(|&keep| keep > 0) else {
            return prefix(text, limit).to_string();
        };
        let kept = prefix(text, keep);
        let next = note(kept.len());
        let output = format!("{}{next}", kept.trim_end_matches('\n'));
        if output.len() <= limit || next == notice {
            return output;
        }
        notice = next;
    }
}

fn read_summary(result: Option<&Read>) -> String {
    match result {
        Some(Read::Success(success)) => match &success.output {
            Some(agent::read_success::Output::Content(content)) if !content.is_empty() => {
                truncate("Read", content, READ_LIMIT)
            }
            Some(agent::read_success::Output::Data(data)) => {
                format!("read binary bytes={}", data.len())
            }
            _ => format!("read success path={}", success.path),
        },
        Some(Read::Error(e)) => e.error.clone(),
        Some(Read::Rejected(e)) => e.reason.clone(),
        Some(Read::FileNotFound(e)) => format!("file not found: {}", e.path),
        Some(Read::PermissionDenied(e)) => format!("permission denied: {}", e.path),
        Some(Read::InvalidFile(e)) => e.reason.clone(),
        None => "unknown read result".into(),
    }
}

/// The arguments as the chat shows them; empty if they were not usable.
fn read_args(args: &Args) -> agent::ReadToolArgs {
    let parsed = || -> Result<agent::ReadToolArgs, String> {
        let path = path(args);
        if path.is_empty() {
            return Err("Read path is required".into());
        }
        Ok(agent::ReadToolArgs {
            path,
            offset: args::int32(args, &["offset"])?,
            limit: args::uint32(args, &["limit"])?.and_then(|limit| i32::try_from(limit).ok()),
            ..Default::default()
        })
    };
    parsed().unwrap_or_default()
}

fn read(args: &Args, result: Option<agent::ReadResult>) -> (String, agent::tool_call::Tool) {
    let payload = match &result {
        Some(result) => read_summary(result.result.as_ref()),
        None => "read result missing".into(),
    };
    let mut shown = read_args(args);
    let failed = |error_message: String| ReadTool::Error(agent::ReadToolError { error_message });
    let converted = match result.map(|r| r.result) {
        None => failed("read result missing".into()),
        Some(None) => failed("unknown read result".into()),
        Some(Some(Read::Success(success))) => {
            if shown.path.is_empty() {
                shown.path.clone_from(&success.path);
            }
            ReadTool::Success(read_success(success))
        }
        Some(Some(_)) => failed(payload.clone()),
    };
    let call = agent::ReadToolCall {
        args: Some(shown),
        result: Some(agent::ReadToolResult {
            result: Some(converted),
        }),
    };
    (payload, agent::tool_call::Tool::ReadToolCall(call))
}

fn read_success(success: agent::ReadSuccess) -> agent::ReadToolSuccess {
    use agent::read_success::Output as In;
    use agent::read_tool_success::Output as Out;

    let empty = match &success.output {
        Some(In::Content(content)) => content.trim().is_empty(),
        Some(In::Data(data)) => data.is_empty(),
        None => true,
    };
    let mut exceeded = success.truncated;
    let output = match success.output {
        Some(In::Content(content)) if !content.is_empty() => {
            let shown = truncate("Read", &content, READ_LIMIT);
            exceeded |= shown != content;
            Some(Out::Content(shown))
        }
        Some(In::Data(data)) if data.len() > BINARY_LIMIT => {
            exceeded = true;
            Some(Out::Content(format!(
                "[truncated: Read binary data result exceeded {BINARY_LIMIT} bytes; showing 0 of {} bytes]",
                data.len()
            )))
        }
        Some(In::Data(data)) if !data.is_empty() => Some(Out::Data(data)),
        _ => None,
    };
    agent::ReadToolSuccess {
        is_empty: empty,
        exceeded_limit: exceeded,
        total_lines: success.total_lines as u32,
        file_size: success.file_size as u32,
        path: success.path,
        output,
        ..Default::default()
    }
}

fn write(args: &Args, result: Option<&agent::WriteResult>) -> (String, agent::tool_call::Tool) {
    let payload = match result.map(|r| r.result.as_ref()) {
        None => "write result missing".into(),
        Some(Some(Write::Success(s))) => {
            match s.file_content_after_write.as_deref().unwrap_or("").trim() {
                "" => format!("write success path={} lines={}", s.path, s.lines_created),
                after => after.to_string(),
            }
        }
        Some(Some(Write::PermissionDenied(e))) => e.error.clone(),
        Some(Some(Write::NoSpace(e))) => format!("no space left: {}", e.path),
        Some(Some(Write::Error(e))) => e.error.clone(),
        Some(Some(Write::Rejected(e))) => e.reason.clone(),
        Some(None) => "unknown write result".into(),
    };
    let contents = args::string(
        args,
        &["contents", "content", "stream_content", "streamContent"],
    );
    let call = agent::EditToolCall {
        args: Some(agent::EditArgs {
            path: path(args),
            stream_content: (!contents.is_empty()).then(|| contents.to_string()),
        }),
        result: Some(edit_result(result)),
    };
    (payload, agent::tool_call::Tool::EditToolCall(call))
}

fn edit_result(result: Option<&agent::WriteResult>) -> agent::EditResult {
    use agent::edit_result::Result as Edit;

    let failed = |path: &str, error: &str, visible: bool| {
        Edit::Error(agent::EditError {
            path: path.into(),
            error: error.into(),
            model_visible_error: (visible && !error.is_empty()).then(|| error.to_string()),
        })
    };
    let converted = match result.map(|r| r.result.as_ref()) {
        None => failed("", "write result missing", false),
        Some(Some(Write::Success(s))) => Edit::Success(agent::EditSuccess {
            path: s.path.clone(),
            after_full_file_content: s.file_content_after_write.clone().unwrap_or_default(),
            ..Default::default()
        }),
        Some(Some(Write::PermissionDenied(e))) => {
            Edit::WritePermissionDenied(agent::EditWritePermissionDenied {
                path: e.path.clone(),
                error: e.error.clone(),
                ..Default::default()
            })
        }
        Some(Some(Write::Rejected(e))) => Edit::Rejected(agent::EditRejected {
            path: e.path.clone(),
            reason: e.reason.clone(),
        }),
        Some(Some(Write::Error(e))) => failed(&e.path, &e.error, true),
        Some(Some(Write::NoSpace(e))) => failed(&e.path, "no space left", true),
        Some(None) => failed("", "unknown write result", false),
    };
    agent::EditResult {
        result: Some(converted),
    }
}

fn delete(
    args: &Args,
    tool_call_id: &str,
    result: Option<agent::DeleteResult>,
) -> (String, agent::tool_call::Tool) {
    use agent::delete_result::Result as Delete;

    let payload = match result.as_ref().map(|r| r.result.as_ref()) {
        None => "delete result missing".into(),
        Some(Some(Delete::Success(s))) => format!("delete success path={}", s.path),
        Some(Some(Delete::FileNotFound(e))) => format!("file not found: {}", e.path),
        Some(Some(Delete::NotFile(e))) => format!("not file: {}", e.path),
        Some(Some(Delete::PermissionDenied(e))) => e.client_visible_error.clone(),
        Some(Some(Delete::FileBusy(e))) => e.path.clone(),
        Some(Some(Delete::Rejected(e))) => e.reason.clone(),
        Some(Some(Delete::Error(e))) => e.error.clone(),
        Some(None) => "unknown delete result".into(),
    };
    let call = agent::DeleteToolCall {
        args: Some(agent::DeleteArgs {
            path: path(args),
            tool_call_id: tool_call_id.into(),
        }),
        result,
    };
    (payload, agent::tool_call::Tool::DeleteToolCall(call))
}

fn lints(args: &Args, result: Option<&agent::DiagnosticsResult>) -> (String, Card) {
    use agent::diagnostics_result::Result as In;
    use agent::read_lints_tool_result::Result as Out;

    let inner = result.map(|r| r.result.as_ref());
    let payload = match inner {
        None => "diagnostics result missing".into(),
        Some(Some(In::Success(s))) => format!(
            "diagnostics success path={} count={}",
            s.path, s.total_diagnostics
        ),
        Some(Some(In::Error(e))) => e.error.clone(),
        Some(Some(In::Rejected(e))) => e.reason.clone(),
        Some(Some(In::FileNotFound(e))) => format!("diagnostics file not found: {}", e.path),
        Some(Some(In::PermissionDenied(e))) => {
            format!("diagnostics permission denied: {}", e.path)
        }
        Some(None) => "unknown diagnostics result".into(),
    };
    let failed = |error_message: &str| {
        Out::Error(agent::ReadLintsToolError {
            error_message: error_message.into(),
        })
    };
    let converted = match inner {
        None => failed("diagnostics result missing"),
        Some(Some(In::Success(s))) => {
            let diagnostics: Vec<agent::DiagnosticItem> = s
                .diagnostics
                .iter()
                .map(|item| agent::DiagnosticItem {
                    severity: item.severity,
                    range: Some(agent::DiagnosticRange {
                        start: item.range.as_ref().and_then(|r| r.start),
                        end: item.range.as_ref().and_then(|r| r.end),
                    }),
                    message: item.message.clone(),
                    source: item.source.clone(),
                    code: item.code.clone(),
                    is_stale: item.is_stale,
                })
                .collect();
            Out::Success(agent::ReadLintsToolSuccess {
                total_files: 1,
                total_diagnostics: i32::try_from(diagnostics.len()).unwrap_or(i32::MAX),
                file_diagnostics: vec![agent::FileDiagnostics {
                    path: s.path.clone(),
                    diagnostics,
                    diagnostics_count: s.total_diagnostics,
                }],
            })
        }
        Some(Some(In::Error(e))) => failed(&e.error),
        Some(Some(In::Rejected(e))) => failed(&e.reason),
        Some(_) => failed("unknown diagnostics result"),
    };
    let call = agent::ReadLintsToolCall {
        args: Some(agent::ReadLintsToolArgs {
            paths: args::strings(args, &["paths"]),
        }),
        result: Some(agent::ReadLintsToolResult {
            result: Some(converted),
        }),
    };
    (payload, Card::ReadLintsToolCall(call))
}

fn canvas(result: Option<&agent::CanvasDiagnosticsResult>) -> String {
    use agent::canvas_diagnostics_result::Result as In;

    match result.map(|r| r.result.as_ref()) {
        None => "canvas diagnostics result missing".into(),
        Some(Some(In::Success(s))) => format!(
            "canvas diagnostics success path={} count={}",
            s.path,
            s.diagnostics.len()
        ),
        Some(Some(In::Error(e))) => e.error.clone(),
        Some(None) => "unknown canvas diagnostics result".into(),
    }
}

/// The longest suffix of at most `limit` bytes that is whole characters.
fn suffix(text: &str, limit: usize) -> &str {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Like [`truncate`], keeping both ends.
fn truncate_middle(tool: &str, text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let original = text.len();
    let note = |shown: usize| {
        format!(
            "\n\n[truncated: {tool} result exceeded {limit} bytes; omitted middle; showing {shown} of {original} bytes]\n\n"
        )
    };
    let mut notice = note(limit);
    loop {
        let Some(keep) = limit.checked_sub(notice.len()).filter(|&keep| keep > 0) else {
            return prefix(text, limit).to_string();
        };
        let (head, tail) = (prefix(text, keep / 2), suffix(text, keep - keep / 2));
        let next = note(head.len() + tail.len());
        let output = format!("{head}{next}{tail}");
        if output.len() <= limit || next == notice {
            return output;
        }
        notice = next;
    }
}

fn fetch(args: &Args, tool_call_id: &str, result: &agent::FetchResult) -> (String, Card) {
    use agent::fetch_result::Result as In;

    const LIMIT: usize = 16 * 1024;
    let payload = match &result.result {
        Some(In::Success(s)) => format!(
            "fetched {} (status {}, content-type {}):\n{}",
            s.url.trim(),
            s.status_code,
            s.content_type.trim(),
            truncate_middle("Fetch content", s.content.trim(), LIMIT)
        ),
        Some(In::Error(e)) => format!("fetch failed: {} (url: {})", e.error.trim(), e.url.trim()),
        None => "fetch completed with no result".into(),
    };
    let call = agent::FetchToolCall {
        args: Some(agent::FetchArgs {
            tool_call_id: tool_call_id.into(),
            url: args::string(args, &["url"]).into(),
        }),
        result: Some(result.clone()),
    };
    (payload, Card::FetchToolCall(call))
}

fn record_screen(
    args: &Args,
    tool_call_id: &str,
    result: &agent::RecordScreenResult,
) -> (String, Card) {
    use agent::record_screen_result::Result as In;

    let payload = match &result.result {
        Some(In::StartSuccess(s)) => format!(
            "screen recording started (prior recording cancelled={}, save_as_filename ignored={})",
            s.was_prior_recording_cancelled, s.was_save_as_filename_ignored
        ),
        Some(In::SaveSuccess(s)) => {
            let mut text = format!(
                "screen recording saved to {} (duration {} ms)",
                s.path.trim(),
                s.recording_duration_ms
            );
            if let Some(reason) = s.requested_file_path_rejected_reason.filter(|&r| r != 0) {
                let name = agent::RequestedFilePathRejectedReason::try_from(reason)
                    .map_or_else(|_| reason.to_string(), |r| r.as_str_name().to_string());
                text.push_str(&format!("; requested file path rejected: {name}"));
            }
            text
        }
        Some(In::DiscardSuccess(_)) => "screen recording discarded".into(),
        Some(In::Failure(f)) => format!("screen recording failed: {}", f.error.trim()),
        None => "screen recording completed with no result".into(),
    };
    let call = agent::RecordScreenToolCall {
        args: Some(agent::RecordScreenArgs {
            tool_call_id: tool_call_id.into(),
            mode: super::recording_mode(args::string(args, &["mode"])).into(),
            ..Default::default()
        }),
        result: Some(result.clone()),
    };
    (payload, Card::RecordScreenToolCall(call))
}

fn shell_input(args: &Args, result: &agent::WriteShellStdinResult) -> (String, Card) {
    use agent::write_shell_stdin_result::Result as In;

    let payload = match &result.result {
        Some(In::Success(s)) => format!(
            "wrote input to shell {} (terminal file length before input: {})",
            s.shell_id, s.terminal_file_length_before_input_written
        ),
        Some(In::Error(e)) => format!("write shell stdin failed: {}", e.error.trim()),
        None => "write shell stdin completed".into(),
    };
    // Unusable arguments show as empty.
    let (shell_id, chars) = match (
        args::uint32(args, &["shell_id", "shellId"]),
        args.get("chars").and_then(|c| c.as_str()),
    ) {
        (Ok(Some(id)), Some(chars)) if id != 0 => (id, chars.to_string()),
        _ => (0, String::new()),
    };
    let call = agent::WriteShellStdinToolCall {
        args: Some(agent::WriteShellStdinArgs { shell_id, chars }),
        result: Some(result.clone()),
    };
    (payload, Card::WriteShellStdinToolCall(call))
}

fn force_background(result: &agent::ForceBackgroundShellResult) -> String {
    use agent::ForceBackgroundShellStatus as Status;

    match Status::try_from(result.status) {
        Ok(Status::Accepted) => "force background shell accepted",
        Ok(Status::NotFound) => "force background shell target not found",
        _ => "force background shell completed",
    }
    .into()
}
