//! Running one tool call for a delegated worker: which calls are turned
//! away, how an MCP tool's call is routed, who is allowed to make it, and
//! where it runs (MCP, the read-only tools here, or the Cursor client).
//!
//! The MCP runtime and the Cursor bridge are behind traits, so that what is
//! decided here (the order of the checks and the words of each answer) can
//! be told apart from what they do.

use std::collections::HashMap;

use serde_json::Value;

use crate::delegated_tools::{Invocation, refusal, tool_allowed};
use crate::go_decode::{Kind, decode_struct};
use crate::history::ConversationFile;
use crate::local_query;
use crate::mcp_routing::rewrite_invocation;
use crate::model::go_json;
use crate::tool_result_replay::limit_result;

/// What a task's MCP calls go through.
pub trait McpRuntime {
    /// The scope a call runs in, given the task's workspace and the server.
    fn resolve_scope(&self, workspace_hint: &str, server: &str) -> String;
    fn call_tool(
        &mut self,
        scope: &str,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Result<Value, String>;
    fn list_resources(&mut self, scope: &str, server: &str) -> Result<Value, String>;
    fn read_resource(&mut self, scope: &str, server: &str, uri: &str) -> Result<Value, String>;
}

/// The Cursor client's exec bridge: what a call that has to run there
/// answers, with the output it had if it failed.
pub trait CursorBridge {
    fn execute(&mut self, invocation: &Invocation) -> (String, Option<String>);
}

/// What a delegated tool call runs against.
pub struct Env<'a> {
    pub workspace_hint: &'a str,
    pub mcp: Option<&'a mut dyn McpRuntime>,
    pub bridge: Option<&'a mut dyn CursorBridge>,
    /// The error text of the task's context once it has ended.
    pub cancelled: &'a dyn Fn() -> Option<String>,
}

const ANONYMOUS_ARGS: &str =
    "struct { Server string \"json:\\\"server\\\"\"; URI string \"json:\\\"uri\\\"\" }";
const ANONYMOUS_SERVER: &str = "struct { Server string \"json:\\\"server\\\"\" }";

fn server_args(raw: &str, with_uri: bool) -> Result<(String, String), String> {
    let mut fields = vec![("server", Kind::Text)];
    if with_uri {
        fields.push(("uri", Kind::Text));
    }
    let decoded = decode_struct(raw, "", "", &fields);
    if let Some(error) = decoded.error {
        let shape = if with_uri {
            ANONYMOUS_ARGS
        } else {
            ANONYMOUS_SERVER
        };
        return Err(error.replace(
            "Go value of type forwarder.",
            &format!("Go value of type {shape}"),
        ));
    }
    Ok((decoded.text("server"), decoded.text("uri")))
}

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or("")
        .to_string()
}

fn marshal_result(result: Result<Value, String>) -> Result<String, String> {
    result.map(|value| go_json::encode(&value))
}

/// Run a call on this side: MCP, the read-only tools, or the client.
pub fn execute_local(env: &mut Env, invocation: &Invocation) -> Result<String, String> {
    let workspace_hint = env.workspace_hint;
    let Some(mcp) = env.mcp.as_deref_mut() else {
        return Err("local delegated tool runtime is unavailable".to_string());
    };
    let tool = invocation.tool_name.trim();
    match tool {
        "CallMcpTool" => {
            let payload =
                cursor_core::agentcore::decode_mcp_tool_payload(base64_of(&invocation.args_json))?;
            let text = |key: &str| payload[key].as_str().unwrap_or("").to_string();
            let name = text("Name");
            let inferred_server =
                cursor_core::agentcore::infer_mcp_server_identifier(name.clone())?;
            let server = first_non_empty(&[
                &text("Server"),
                &text("ProviderIdentifier"),
                &inferred_server,
            ]);
            let inferred_tool = cursor_core::agentcore::infer_mcp_tool_name(server.clone(), name)?;
            let tool_name = first_non_empty(&[&text("ToolName"), &inferred_tool]);
            let scope = mcp.resolve_scope(workspace_hint, &server);
            marshal_result(mcp.call_tool(&scope, &server, &tool_name, &payload["Arguments"]))
        }
        "ListMcpResources" => {
            let (server, _) = server_args(&invocation.args_json, false)?;
            let server = server.trim().to_string();
            let scope = mcp.resolve_scope(workspace_hint, &server);
            marshal_result(mcp.list_resources(&scope, &server))
        }
        "FetchMcpResource" => {
            let (server, uri) = server_args(&invocation.args_json, true)?;
            let server = server.trim().to_string();
            let scope = mcp.resolve_scope(workspace_hint, &server);
            marshal_result(mcp.read_resource(&scope, &server, uri.trim()))
        }
        // Read-only queries run here: the client no longer answers them once
        // the worker's bubble has ended, which would leave the task stuck.
        "Read" | "Ls" | "Glob" | "Grep" | "ReadLints" => local_query::execute(
            &invocation.tool_name,
            &invocation.args_json,
            workspace_hint,
            env.cancelled,
        ),
        _ => {
            let Some(bridge) = env.bridge.as_deref_mut() else {
                return Err(format!(
                    "tool {} requires the Cursor delegated exec bridge",
                    crate::go_fmt::quoted(tool)
                ));
            };
            match bridge.execute(invocation) {
                (output, Some(error)) => {
                    let _ = output;
                    Err(error)
                }
                (output, None) => Ok(output),
            }
        }
    }
}

fn base64_of(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
}

/// What a worker is told about one call: the result, or why it did not run.
pub fn execute_tool(
    env: &mut Env,
    permissions: &HashMap<String, bool>,
    conversation: &ConversationFile,
    invocation: &Invocation,
) -> String {
    if let Some(message) = refusal(&invocation.tool_name) {
        return message.to_string();
    }
    let (routed, is_mcp) = match rewrite_invocation(conversation, invocation) {
        Ok(result) => result,
        Err(error) => return format!("tool routing failed: {error}"),
    };
    let permission_name = if is_mcp {
        "CallMcpTool"
    } else {
        invocation.tool_name.trim()
    };
    if !tool_allowed(permissions, permission_name) {
        return format!("tool permission denied: {}", invocation.tool_name.trim());
    }
    match execute_local(env, &routed) {
        Err(error) => format!("tool execution failed: {error}"),
        Ok(output) => {
            let output = output.trim();
            limit_result(&invocation.tool_name, output, output, false, false)
        }
    }
}
