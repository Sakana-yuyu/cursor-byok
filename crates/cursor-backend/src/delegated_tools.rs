//! Which tools a delegated worker may see and call, and how its tool calls
//! are written back into its history. A worker runs inside the proxy, so it
//! gets only read-only and MCP tools: anything that needs the Cursor client's
//! terminal or cards would hang it.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::communicate_update;
use crate::model::types::{Message, ToolCall, ToolFunction};

/// Said to the model when it tries to start a subagent from inside one.
pub const NESTED_TASK_DENIED: &str = "工具不可用：委派 worker 不能嵌套调用 Task 工具。请直接完成当前任务或在结果中说明无法执行子代理委派。";

/// Said to the model when it tries a terminal tool.
pub const TERMINAL_DENIED: &str = "工具不可用：委派 worker 不能执行 Shell/终端工具。请使用只读工具（Read/Grep/Glob/Ls）或 MCP 工具完成当前任务。";

/// Tools that need the Cursor client to act on them: the terminal ones, and
/// `UpdateCurrentStep`, which writes to a Task card a worker does not have.
pub fn needs_cursor_interaction(tool_name: &str) -> bool {
    matches!(
        tool_name.trim(),
        "Shell"
            | "AwaitShell"
            | "WriteShellStdin"
            | "ForceBackgroundShell"
            | "ForceBackgroundSubagent"
    ) || tool_name.trim() == communicate_update::TOOL_NAME
}

/// A tool nobody has configured is allowed; so is any when nothing is.
pub fn tool_allowed(permissions: &HashMap<String, bool>, tool_name: &str) -> bool {
    if permissions.is_empty() {
        return true;
    }
    permissions.get(tool_name.trim()).copied().unwrap_or(true)
}

/// The reply to a call that must not run at all, before any routing: a
/// nested `Task`, or a tool that needs the client's terminal.
pub fn refusal(tool_name: &str) -> Option<&'static str> {
    let name = tool_name.trim();
    if name == "Task" {
        Some(NESTED_TASK_DENIED)
    } else if needs_cursor_interaction(name) {
        Some(TERMINAL_DENIED)
    } else {
        None
    }
}

/// A JSON value with its objects kept in source order, so that keys Go
/// treats as the same field (`name`, `NAME`) are read in the order written.
enum Ordered {
    Null,
    Text(String),
    Object(Vec<(String, Ordered)>),
    Other(&'static str),
}

impl Ordered {
    fn kind(&self) -> &'static str {
        match self {
            Ordered::Null => "null",
            Ordered::Text(_) => "string",
            Ordered::Object(_) => "object",
            Ordered::Other(kind) => kind,
        }
    }
}

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = Ordered;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Ordered, E> {
                Ok(Ordered::Other("bool"))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Ordered, E> {
                Ok(Ordered::Other("number"))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Ordered, E> {
                Ok(Ordered::Other("number"))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Ordered, E> {
                Ok(Ordered::Other("number"))
            }

            fn visit_str<E>(self, text: &str) -> Result<Ordered, E> {
                Ok(Ordered::Text(text.to_string()))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Ordered, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(Ordered::Other("array"))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Ordered, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, Ordered>()? {
                    entries.push(entry);
                }
                Ok(Ordered::Object(entries))
            }
        }
        deserializer.deserialize_any(Reader)
    }
}

const DESCRIPTOR_TYPE: &str =
    "struct { Function struct { Name string \"json:\\\"name\\\"\" } \"json:\\\"function\\\"\" }";
const FUNCTION_TYPE: &str = "struct { Name string \"json:\\\"name\\\"\" }";

/// The name in a tool descriptor (`{"function":{"name":...}}`), with Go's
/// decoding rules: keys match without regard to case, the last one wins, and
/// a field of the wrong type is an error (the first one is reported).
pub fn descriptor_name(raw: &str) -> Result<String, String> {
    let value: Ordered = serde_json::from_str(raw).map_err(|error| {
        if error.is_eof() {
            "decode tool descriptor failed: unexpected end of JSON input".to_string()
        } else {
            format!("decode tool descriptor failed: {error}")
        }
    })?;
    let entries: &[(String, Ordered)] = match &value {
        Ordered::Null => &[],
        Ordered::Object(entries) => entries,
        other => {
            return Err(format!(
                "decode tool descriptor failed: json: cannot unmarshal {} into Go value of type {DESCRIPTOR_TYPE}",
                other.kind()
            ));
        }
    };
    let mut name = String::new();
    let mut failure: Option<String> = None;
    for (key, function) in entries {
        if !key.eq_ignore_ascii_case("function") {
            continue;
        }
        match function {
            Ordered::Null => {}
            Ordered::Object(inner) => {
                for (field, value) in inner {
                    if !field.eq_ignore_ascii_case("name") {
                        continue;
                    }
                    match value {
                        Ordered::Null => {}
                        Ordered::Text(text) => name = text.clone(),
                        other => {
                            failure.get_or_insert_with(|| {
                                format!(
                                    "json: cannot unmarshal {} into Go struct field .function.name of type string",
                                    other.kind()
                                )
                            });
                        }
                    }
                }
            }
            other => {
                failure.get_or_insert_with(|| {
                    format!(
                        "json: cannot unmarshal {} into Go struct field .function of type {FUNCTION_TYPE}",
                        other.kind()
                    )
                });
            }
        }
    }
    if let Some(failure) = failure {
        return Err(format!("decode tool descriptor failed: {failure}"));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("tool descriptor name is required".to_string());
    }
    Ok(name.to_string())
}

/// The descriptors a worker may be given. A whitelist, when there is one,
/// keeps only what it names; `Task` and the terminal tools always go; a
/// tool that is denied is dropped, an MCP tool under the name `CallMcpTool`.
pub fn filter_tools(
    tools: &[String],
    permissions: &HashMap<String, bool>,
    mcp_tool_names: &HashSet<String>,
    whitelist: &[String],
) -> Result<Vec<String>, String> {
    let mut kept = Vec::with_capacity(tools.len());
    for raw in tools {
        let name = descriptor_name(raw)?;
        if !whitelist.is_empty() && !whitelist.iter().any(|item| item.trim() == name) {
            continue;
        }
        if name == "Task" || needs_cursor_interaction(&name) {
            continue;
        }
        let permission_name = if mcp_tool_names.contains(&name) {
            "CallMcpTool"
        } else {
            name.as_str()
        };
        if !tool_allowed(permissions, permission_name) {
            continue;
        }
        kept.push(raw.clone());
    }
    Ok(kept)
}

/// A tool call as the model made it, with what a provider needs to replay it.
#[derive(Clone, Debug, Default)]
pub struct Invocation {
    pub call_id: String,
    pub tool_name: String,
    pub args_json: String,
    pub reasoning_content: String,
    pub reasoning_signature: String,
    pub reasoning_signature_source: String,
    pub reasoning_provider_item_id: String,
    pub reasoning_provider_status: String,
    pub reasoning_provider_summary: Value,
    pub provider_item_id: String,
    pub provider_call_id: String,
    pub provider_status: String,
}

/// The assistant message that carries a batch of tool calls into the worker's
/// history. The first call's reasoning travels with the message.
pub fn assistant_tool_message(text: &str, invocations: &[Invocation]) -> Message {
    let mut message = Message {
        role: "assistant".to_string(),
        content: text.trim().to_string(),
        ..Message::default()
    };
    if let Some(first) = invocations.first() {
        message.reasoning_content = first.reasoning_content.trim().to_string();
        message.reasoning_signature = first.reasoning_signature.trim().to_string();
        message.reasoning_signature_source = first.reasoning_signature_source.trim().to_string();
        message.openai_responses_reasoning_id = first.reasoning_provider_item_id.trim().to_string();
        message.openai_responses_reasoning_status =
            first.reasoning_provider_status.trim().to_string();
        message.openai_responses_reasoning_summary = first.reasoning_provider_summary.clone();
    }
    message.tool_calls = invocations
        .iter()
        .map(|invocation| ToolCall {
            id: invocation.call_id.trim().to_string(),
            call_type: "function".to_string(),
            function: ToolFunction {
                name: invocation.tool_name.trim().to_string(),
                arguments: invocation.args_json.clone(),
            },
            openai_responses_id: invocation.provider_item_id.trim().to_string(),
            openai_responses_call_id: invocation.provider_call_id.trim().to_string(),
            openai_responses_status: invocation.provider_status.trim().to_string(),
            ..ToolCall::default()
        })
        .collect();
    message
}

/// Give every call in a batch an id of its own: a blank one becomes
/// `delegated-tool-N`, a repeat gets `-N` added.
pub fn normalize_ids(invocations: &mut [Invocation]) {
    let mut used: HashSet<String> = HashSet::new();
    for (index, invocation) in invocations.iter_mut().enumerate() {
        let mut id = invocation.call_id.trim().to_string();
        if id.is_empty() {
            id = format!("delegated-tool-{}", index + 1);
        }
        if used.contains(&id) {
            id = format!("{id}-{}", index + 1);
        }
        used.insert(id.clone());
        invocation.call_id = id;
    }
}
