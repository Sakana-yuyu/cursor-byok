//! Turns a model's tool call into an instruction for the Cursor client, and
//! the client's answer back into a tool result.
//!
//! Port of parts of `internal/backend/agent/bridge/exec`.

pub mod args;
mod external;
pub mod interaction;
pub mod results;
mod shell;
mod task;

pub use external::computer_actions;
pub use task::OpenContext;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_proto::agent::v1 as agent;
use serde_json::Value;

use agent::exec_server_message::Message as Exec;

/// A tool call as the model made it.
#[derive(Debug, Clone, Default)]
pub struct ToolInvocation {
    pub call_id: String,
    pub name: String,
    /// The arguments as raw JSON.
    pub arguments: String,
}

/// An instruction the client has not answered yet.
#[derive(Debug, Clone, Default)]
pub struct PendingExec {
    pub message_id: u32,
    pub exec_id: String,
    pub tool_call_id: String,
    /// Kept to describe the finished call.
    pub arguments: String,
    pub kind: &'static str,
    /// Unset for the kinds that no watchdog times.
    pub opened_at: Option<SystemTime>,
    /// Output a `Shell` call has produced so far; the caller adds to it as
    /// the stream arrives.
    pub stdout: String,
    pub stderr: String,
    /// The provider pass the instruction was opened on.
    pub provider_pass: i32,
    /// The model call whose tool invocation opened it.
    pub model_call_id: String,
    /// The thinking the call was made with, for the checkpoint's replay.
    pub reasoning_content: String,
    pub reasoning_signature: String,
    pub reasoning_signature_source: String,
    /// Where a streaming shell stands: opened, started, streaming, and on.
    pub stream_state: String,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// Not a tool this bridge runs.
    #[error("unsupported exec tool: {0}")]
    Unsupported(String),
    #[error("decode {tool} args failed: {reason}")]
    Arguments { tool: &'static str, reason: String },
    #[error("{0}")]
    Missing(&'static str),
    /// Arguments that decoded but ask for something there is not.
    #[error("{0}")]
    Rejected(String),
}

#[derive(Debug, Default)]
pub struct Bridge {
    message_id: AtomicU32,
}

/// The field a Go struct would take: the exact name, else ignoring case.
fn field<'a>(object: &'a args::Args, name: &str) -> Option<&'a Value> {
    object.get(name).or_else(|| {
        object
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

fn typed_string(object: &args::Args, name: &str) -> Result<String, String> {
    match field(object, name) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{name} must be a string")),
    }
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

/// The arguments of a `Grep` call, filled as far as they were usable.
pub(crate) fn grep(args: &args::Args, call_id: &str) -> (agent::GrepArgs, Result<(), String>) {
    let text = |keys: &[&str]| non_empty(args::string(args, keys).trim());
    let mut grep = agent::GrepArgs {
        pattern: text(&["pattern"]).unwrap_or_default(),
        path: text(&["path"]),
        glob: text(&["glob"]),
        output_mode: text(&["output_mode", "outputMode"]),
        r#type: text(&["type"]),
        tool_call_id: call_id.trim().to_string(),
        ..Default::default()
    };
    let mut rest = || -> Result<(), String> {
        if grep.pattern.is_empty() {
            return Err("Grep pattern is required".into());
        }
        grep.context_before = args::int32(args, &["-B"])?;
        grep.context_after = args::int32(args, &["-A"])?;
        grep.context = args::int32(args, &["-C"])?;
        grep.case_insensitive = args::boolean(args, "-i")?;
        grep.head_limit = args::int32(args, &["head_limit", "headLimit"])?;
        grep.multiline = args::boolean(args, "multiline")?;
        grep.offset = args::int32(args, &["offset"])?;
        Ok(())
    };
    let outcome = rest();
    (grep, outcome)
}

fn recording_mode(mode: &str) -> agent::RecordingMode {
    match mode.trim().to_lowercase().as_str() {
        "save_recording" | "save" | "stop" => agent::RecordingMode::SaveRecording,
        "discard_recording" | "discard" => agent::RecordingMode::DiscardRecording,
        _ => agent::RecordingMode::StartRecording,
    }
}

impl Bridge {
    /// Never zero, which the client reads as unset.
    fn next_id(&self) -> u32 {
        loop {
            let id = self
                .message_id
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            if id != 0 {
                return id;
            }
        }
    }

    pub fn open(
        &self,
        call: &ToolInvocation,
    ) -> Result<(agent::AgentServerMessage, PendingExec), OpenError> {
        self.open_in(&OpenContext::default(), call)
    }

    /// [`Bridge::open`] for a conversation that subagents would descend from.
    pub fn open_in(
        &self,
        context: &OpenContext,
        call: &ToolInvocation,
    ) -> Result<(agent::AgentServerMessage, PendingExec), OpenError> {
        let (kind, tool) = match call.name.trim().to_lowercase().as_str() {
            "read" => ("read", "Read"),
            "write" => ("write", "Write"),
            "delete" => ("delete", "Delete"),
            "glob" => ("glob", "Glob"),
            "grep" => ("grep", "Grep"),
            "readlints" => ("diagnostics", "ReadLints"),
            "canvasdiagnostics" => ("canvas_diagnostics", "CanvasDiagnostics"),
            "ls" => ("ls", "Ls"),
            "writeshellstdin" => ("write_shell_stdin", "WriteShellStdin"),
            "forcebackgroundshell" => ("force_background_shell", "ForceBackgroundShell"),
            "forcebackgroundsubagent" => ("force_background_subagent", "ForceBackgroundSubagent"),
            "fetch" => ("fetch", "Fetch"),
            "recordscreen" => ("record_screen", "RecordScreen"),
            "shell" | "bash" => ("shell", "Shell"),
            "callmcptool" => ("mcp", "CallMcpTool"),
            "listmcpresources" => ("list_mcp_resources", "ListMcpResources"),
            "fetchmcpresource" => ("read_mcp_resource", "FetchMcpResource"),
            "getmcptools" => ("mcp_state", "GetMcpTools"),
            "searchconversations" => ("conversation_search", "SearchConversations"),
            "task" => ("subagent", "Task"),
            "subagentawait" => ("subagent_await", "SubagentAwait"),
            "gitdiff" => ("git_diff", "GitDiff"),
            "computeruse" => ("computer_use", "ComputerUse"),
            _ => return Err(OpenError::Unsupported(call.name.clone())),
        };
        let message = self.instruction(context, kind, tool, call)?;
        let timed = !matches!(
            kind,
            "write" | "delete" | "diagnostics" | "mcp" | "list_mcp_resources" | "read_mcp_resource"
        );
        let (server, mut pending) = self.send(kind, kind, message);
        pending.tool_call_id = call.call_id.clone();
        pending.arguments = call.arguments.clone();
        pending.opened_at = pending.opened_at.filter(|_| timed);
        Ok((server, pending))
    }

    /// Asks the client to run a hook. `kind` is `execute_hook`, or
    /// `execute_hook_pre_compact` ahead of compacting the conversation.
    pub fn open_hook(
        &self,
        request: agent::ExecuteHookRequest,
        kind: &'static str,
    ) -> (agent::AgentServerMessage, PendingExec) {
        let message = Exec::ExecuteHookArgs(agent::ExecuteHookArgs {
            request: Some(request),
        });
        self.send(kind, "hook", message)
    }

    /// Numbers an instruction and remembers that an answer is due.
    fn send(
        &self,
        kind: &'static str,
        label: &str,
        message: Exec,
    ) -> (agent::AgentServerMessage, PendingExec) {
        let message_id = self.next_id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let exec_id = format!("exec-{}-{nanos}", label.replace('_', "-"));
        let server = agent::AgentServerMessage {
            message: Some(agent::agent_server_message::Message::ExecServerMessage(
                agent::ExecServerMessage {
                    id: message_id,
                    exec_id: exec_id.clone(),
                    message: Some(message),
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        let pending = PendingExec {
            message_id,
            exec_id,
            tool_call_id: String::new(),
            arguments: String::new(),
            kind,
            stdout: String::new(),
            stderr: String::new(),
            opened_at: Some(SystemTime::now()),
            provider_pass: 0,
            model_call_id: String::new(),
            reasoning_content: String::new(),
            reasoning_signature: String::new(),
            reasoning_signature_source: String::new(),
            stream_state: "opened".into(),
        };
        (server, pending)
    }

    fn instruction(
        &self,
        context: &OpenContext,
        kind: &str,
        tool: &'static str,
        call: &ToolInvocation,
    ) -> Result<Exec, OpenError> {
        let invalid = |reason: String| OpenError::Arguments { tool, reason };
        // Go decodes these into a struct, which needs some JSON.
        let structured = matches!(
            kind,
            "ls" | "fetch"
                | "record_screen"
                | "list_mcp_resources"
                | "read_mcp_resource"
                | "computer_use"
        );
        if structured && call.arguments.trim().is_empty() {
            return Err(invalid("unexpected end of JSON input".into()));
        }
        // MCP arguments have their own, more lenient decoder.
        if kind == "mcp" {
            return mcp(call).map(Exec::McpArgs).map_err(invalid);
        }
        let args = args::decode(&call.arguments).map_err(invalid)?;
        let tool_call_id = call.call_id.clone();
        // Claude models often use Claude Code's parameter names.
        let path = || {
            args::string(&args, &["path", "file_path", "filePath"])
                .trim()
                .to_string()
        };
        Ok(match kind {
            "read" => {
                let path = path();
                if path.is_empty() {
                    return Err(invalid("Read path is required".into()));
                }
                Exec::ReadArgs(agent::ReadArgs {
                    path,
                    tool_call_id,
                    offset: args::int32(&args, &["offset"]).map_err(invalid)?,
                    limit: args::uint32(&args, &["limit"]).map_err(invalid)?,
                    ..Default::default()
                })
            }
            "write" => Exec::WriteArgs(agent::WriteArgs {
                path: path(),
                file_text: args::string(&args, &["contents", "content"]).to_string(),
                encoding_hint: Some("utf-8".into()),
                tool_call_id,
                return_file_content_after_write: true,
                ..Default::default()
            }),
            "delete" => Exec::DeleteArgs(agent::DeleteArgs {
                path: path(),
                tool_call_id,
            }),
            "glob" => {
                let pattern = args::string(&args, &["glob_pattern", "globPattern", "pattern"]);
                let directory =
                    args::string(&args, &["target_directory", "targetDirectory", "path"]);
                if pattern.trim().is_empty() {
                    return Err(OpenError::Missing("glob pattern is required"));
                }
                Exec::GrepArgs(agent::GrepArgs {
                    glob: Some(pattern.trim().to_string()),
                    path: non_empty(directory.trim()),
                    output_mode: Some("files_with_matches".into()),
                    tool_call_id,
                    ..Default::default()
                })
            }
            "grep" => {
                let (grep, outcome) = grep(&args, &call.call_id);
                outcome.map_err(invalid)?;
                Exec::GrepArgs(grep)
            }
            "diagnostics" => Exec::DiagnosticsArgs(agent::DiagnosticsArgs {
                path: args::strings(&args, &["paths"])
                    .into_iter()
                    .next()
                    .unwrap_or_default(),
                tool_call_id,
            }),
            "canvas_diagnostics" => {
                let path = args::string(&args, &["path"]).trim().to_string();
                if path.is_empty() {
                    return Err(OpenError::Missing("CanvasDiagnostics path is required"));
                }
                Exec::CanvasDiagnosticsArgs(agent::CanvasDiagnosticsArgs { path, tool_call_id })
            }
            "ls" => {
                let ignore = match field(&args, "ignore") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(value) => {
                        serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))?
                    }
                };
                Exec::LsArgs(agent::LsArgs {
                    path: typed_string(&args, "path").map_err(invalid)?.trim().into(),
                    ignore,
                    tool_call_id,
                    ..Default::default()
                })
            }
            "write_shell_stdin" => {
                let shell_id = args::uint32(&args, &["shell_id", "shellId"])
                    .map_err(invalid)?
                    .filter(|&id| id != 0)
                    .ok_or_else(|| invalid("WriteShellStdin shell_id is required".into()))?;
                let chars = match args.get("chars") {
                    Some(Value::String(chars)) => chars.clone(),
                    None | Some(Value::Null) => {
                        return Err(invalid("WriteShellStdin chars is required".into()));
                    }
                    Some(_) => {
                        return Err(invalid("WriteShellStdin chars must be a string".into()));
                    }
                };
                Exec::WriteShellStdinArgs(agent::WriteShellStdinArgs { shell_id, chars })
            }
            "force_background_shell" | "force_background_subagent" => {
                let target = args::string(&args, &["tool_call_id", "toolCallId"])
                    .trim()
                    .to_string();
                if target.is_empty() {
                    return Err(invalid(format!("{tool} tool_call_id is required")));
                }
                if kind == "force_background_shell" {
                    Exec::ForceBackgroundShellArgs(agent::ForceBackgroundShellArgs {
                        tool_call_id: target,
                    })
                } else {
                    Exec::ForceBackgroundSubagentArgs(agent::ForceBackgroundSubagentArgs {
                        tool_call_id: target,
                    })
                }
            }
            "fetch" => {
                let url = typed_string(&args, "url")
                    .map_err(invalid)?
                    .trim()
                    .to_string();
                if url.is_empty() {
                    return Err(OpenError::Missing("Fetch url is required"));
                }
                Exec::FetchArgs(agent::FetchArgs { url, tool_call_id })
            }
            "record_screen" => {
                let mode = typed_string(&args, "mode").map_err(invalid)?;
                let filename = ["save_as_filename", "saveAsFilename"]
                    .iter()
                    .map(|name| typed_string(&args, name))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(invalid)?
                    .iter()
                    .map(|name| name.trim())
                    .find(|name| !name.is_empty())
                    .map(String::from);
                Exec::RecordScreenArgs(agent::RecordScreenArgs {
                    mode: recording_mode(&mode).into(),
                    tool_call_id,
                    save_as_filename: filename,
                    ..Default::default()
                })
            }
            "shell" => {
                Exec::ShellStreamArgs(shell::instruction(&args, tool_call_id).map_err(invalid)?)
            }
            "list_mcp_resources" => {
                let server = typed_string(&args, "server").map_err(invalid)?;
                Exec::ListMcpResourcesExecArgs(agent::ListMcpResourcesExecArgs {
                    server: non_empty(server.trim()),
                })
            }
            "read_mcp_resource" => {
                let text = |name| typed_string(&args, name).map_err(invalid);
                Exec::ReadMcpResourceExecArgs(agent::ReadMcpResourceExecArgs {
                    server: text("server")?.trim().into(),
                    uri: text("uri")?.trim().into(),
                    download_path: non_empty(text("downloadPath")?.trim()),
                    ..Default::default()
                })
            }
            "mcp_state" => {
                let pattern = args::string(&args, &["pattern"]).trim().to_string();
                // Checked now, applied to the client's answer.
                if !pattern.is_empty() {
                    regex::RegexBuilder::new(&pattern)
                        .case_insensitive(true)
                        .build()
                        .map_err(|e| {
                            invalid(format!(
                                "GetMcpTools pattern is not a valid regular expression: {e}"
                            ))
                        })?;
                }
                let server =
                    args::string(&args, &["server", "server_identifier", "serverIdentifier"]);
                Exec::McpStateExecArgs(agent::McpStateExecArgs {
                    server_identifiers: non_empty(server.trim()).into_iter().collect(),
                    ..Default::default()
                })
            }
            "conversation_search" => {
                let query = args::string(&args, &["query", "q"]).trim().to_string();
                let limit = args::int32(&args, &["limit", "max_results", "maxResults"])
                    .map_err(invalid)?
                    .filter(|&limit| limit > 0)
                    .map_or(20, |limit| limit.min(50));
                if query.is_empty() {
                    return Err(OpenError::Missing(
                        "SearchConversations requires a non-empty query",
                    ));
                }
                Exec::ConversationSearchArgs(agent::ConversationSearchArgs {
                    query,
                    tool_call_id,
                    limit: Some(limit),
                })
            }
            "subagent" => Exec::SubagentArgs(
                task::instruction(&args, context, tool_call_id).map_err(invalid)?,
            ),
            "subagent_await" => Exec::SubagentAwaitArgs(task::wait(&args).map_err(invalid)?),
            "git_diff" => {
                Exec::GitDiffRequest(external::diff(&args, &context.workspace).map_err(invalid)?)
            }
            "computer_use" => {
                let actions = computer_actions(&call.arguments).map_err(invalid)?;
                if actions.is_empty() {
                    return Err(OpenError::Missing("ComputerUse actions are required"));
                }
                Exec::ComputerUseArgs(agent::ComputerUseArgs {
                    tool_call_id,
                    actions,
                    ..Default::default()
                })
            }
            _ => return Err(OpenError::Unsupported(call.name.clone())),
        })
    }
}

fn mcp(call: &ToolInvocation) -> Result<agent::McpArgs, String> {
    let payload =
        cursor_core::agentcore::decode_mcp_tool_payload(STANDARD.encode(&call.arguments))?;
    let text = |key: &str| payload[key].as_str().unwrap_or_default().to_string();
    let name = text("Name");
    let mut server = text("Server");
    if server.is_empty() {
        server = text("ProviderIdentifier");
    }
    let mut tool_name = text("ToolName");
    if tool_name.is_empty() {
        tool_name = cursor_core::agentcore::infer_mcp_tool_name(server.clone(), name.clone())?;
    }
    if server.is_empty() && !name.is_empty() {
        server = cursor_core::agentcore::infer_mcp_server_identifier(name)?;
    }
    let lookup = match (server.as_str(), tool_name.as_str()) {
        (_, "") => String::new(),
        ("", tool) => tool.into(),
        (server, tool) => format!("{server}-{tool}"),
    };
    Ok(agent::McpArgs {
        name: lookup,
        args: payload["Arguments"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), proto_value(value)))
            .collect(),
        tool_call_id: call.call_id.clone(),
        provider_identifier: server,
        tool_name,
        ..Default::default()
    })
}

/// A JSON value as `google.protobuf.Value`.
fn proto_value(value: &Value) -> prost_types::Value {
    use prost_types::value::Kind;
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(flag) => Kind::BoolValue(*flag),
        Value::Number(number) => Kind::NumberValue(number.as_f64().unwrap_or_default()),
        Value::String(text) => Kind::StringValue(text.clone()),
        Value::Array(items) => Kind::ListValue(prost_types::ListValue {
            values: items.iter().map(proto_value).collect(),
        }),
        Value::Object(fields) => Kind::StructValue(prost_types::Struct {
            fields: fields
                .iter()
                .map(|(key, value)| (key.clone(), proto_value(value)))
                .collect(),
        }),
    };
    prost_types::Value { kind: Some(kind) }
}
