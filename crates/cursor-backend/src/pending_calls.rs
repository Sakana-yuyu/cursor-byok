//! The tool calls a turn is still waiting on, written as the assistant
//! output they would have been (Go `buildPendingToolCalls`), so that what is
//! sent to a provider again includes them.

use std::cmp::Ordering;
use std::time::SystemTime;

use serde_json::value::RawValue;

use crate::model::go_json;

/// The tool an exec of this kind stands for; empty for none.
pub fn tool_for_exec_kind(kind: &str) -> &'static str {
    match kind.trim() {
        "read" => "Read",
        "write" => "Write",
        "delete" => "Delete",
        "glob" => "Glob",
        "grep" => "Grep",
        "diagnostics" => "ReadLints",
        "ls" => "Ls",
        "mcp" => "CallMcpTool",
        "list_mcp_resources" => "ListMcpResources",
        "read_mcp_resource" => "FetchMcpResource",
        "shell" => "Shell",
        "await_shell" => "AwaitShell",
        "write_shell_stdin" => "WriteShellStdin",
        "force_background_shell" => "ForceBackgroundShell",
        "subagent" | "delegation_aggregate" => "Task",
        "git_diff" => "GitDiff",
        "mcp_state" => "GetMcpTools",
        "conversation_search" => "SearchConversations",
        "fetch" => "Fetch",
        "record_screen" => "RecordScreen",
        "computer_use" => "ComputerUse",
        "force_background_subagent" => "ForceBackgroundSubagent",
        "subagent_await" => "SubagentAwait",
        _ => "",
    }
}

/// A call that has not been answered.
#[derive(Clone, Debug, Default)]
pub struct PendingCall<'a> {
    pub opened_at: Option<SystemTime>,
    pub tool_call_id: &'a str,
    pub tool_name: &'a str,
    pub arguments: &'a str,
    pub reasoning: &'a str,
    pub signature: &'a str,
}

/// How a call waiting on the client is ordered among calls that opened at
/// the same time.
pub fn exec_sort_key(message_id: u32) -> String {
    format!("exec-{message_id:020}")
}

/// How a question waiting on the client is ordered among calls that opened at
/// the same time.
pub fn interaction_sort_key(interaction_id: &str) -> String {
    format!("interaction-{}", interaction_id.trim())
}

/// `arguments` as Go writes a raw JSON value into a message: whitespace
/// between tokens is dropped and `<`, `>`, `&` are escaped. None for text
/// that is not JSON.
fn raw_arguments(arguments: &str) -> Option<String> {
    if serde_json::from_str::<&RawValue>(arguments).is_err() {
        return None;
    }
    let mut out = String::with_capacity(arguments.len());
    let (mut in_string, mut escaped) = (false, false);
    for c in arguments.chars() {
        if in_string {
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if matches!(c, ' ' | '\t' | '\n' | '\r') {
            continue;
        } else {
            in_string = c == '"';
        }
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    Some(out)
}

/// The assistant message a pending call stands for. None when it has no call
/// id or tool, or its arguments are not JSON.
pub fn encode_call(call: &PendingCall<'_>) -> Option<String> {
    let call_id = call.tool_call_id.trim();
    let tool_name = call.tool_name.trim();
    if call_id.is_empty() || tool_name.is_empty() {
        return None;
    }
    let mut contents = Vec::with_capacity(2);
    if !call.reasoning.trim().is_empty() {
        let mut item = format!(
            r#"{{"type":"reasoning","text":{}"#,
            go_json::encode_str(call.reasoning)
        );
        let signature = call.signature.trim();
        if !signature.is_empty() {
            item.push_str(&format!(
                r#","signature":{}"#,
                go_json::encode_str(signature)
            ));
        }
        item.push('}');
        contents.push(item);
    }
    let mut item = format!(
        r#"{{"type":"tool-call","toolCallId":{},"toolName":{}"#,
        go_json::encode_str(call_id),
        go_json::encode_str(tool_name)
    );
    if !call.arguments.is_empty() {
        item.push_str(&format!(r#","args":{}"#, raw_arguments(call.arguments)?));
    }
    item.push('}');
    contents.push(item);
    Some(format!(
        r#"{{"id":"1","role":"assistant","content":[{}]}}"#,
        contents.join(",")
    ))
}

/// The assistant messages for the calls still waiting, earliest opened
/// first (those with no opening time last), ties by sort key. `calls` come
/// with their sort keys.
pub fn build(calls: &[(String, PendingCall<'_>)]) -> Vec<String> {
    let mut items: Vec<(&String, &PendingCall<'_>, String)> = calls
        .iter()
        .filter_map(|(key, call)| encode_call(call).map(|raw| (key, call, raw)))
        .collect();
    items.sort_by(|(left_key, left, _), (right_key, right, _)| {
        match (left.opened_at, right.opened_at) {
            (Some(a), Some(b)) if a != b => a.cmp(&b),
            (None, None) => left_key.cmp(right_key),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            _ => left_key.cmp(right_key),
        }
    });
    items.into_iter().map(|(_, _, raw)| raw).collect()
}
