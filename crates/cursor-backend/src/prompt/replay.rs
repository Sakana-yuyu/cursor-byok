//! Past tool calls and steps, as the messages that told the model about them.

use cursor_proto::DESCRIPTORS;
use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use prost_reflect::{DynamicMessage, ReflectMessage, Value};
use serde_json::Value as Json;

use crate::model::go_json;
use crate::model::types::{Message, ToolCall, ToolFunction};

use super::{message, proto_json};

struct Shape {
    name: String,
    arguments: String,
    /// Unset while the call has no result.
    result: Option<String>,
}

/// Which tool a call is of, and its arguments and result as JSON. Read through
/// the descriptors, so that every tool the protocol has is covered.
fn shape(call: &agent::ToolCall) -> Option<Shape> {
    let descriptor = DESCRIPTORS.get_message_by_name("agent.v1.ToolCall")?;
    let dynamic =
        DynamicMessage::decode(descriptor.clone(), call.encode_to_vec().as_slice()).ok()?;
    let oneof = descriptor.oneofs().find(|oneof| oneof.name() == "tool")?;
    let field = oneof.fields().find(|field| dynamic.has_field(field))?;
    let selected = dynamic.get_field(&field);
    let selected = selected.as_message()?;

    let part = |name: &str| -> Option<String> {
        let field = selected.descriptor().get_field_by_name(name)?;
        if !selected.has_field(&field) {
            return None;
        }
        match selected.get_field(&field).as_ref() {
            Value::Message(child) => Some(
                serde_json::to_value(child)
                    .map(|value| go_json::encode(&value))
                    .unwrap_or_default(),
            ),
            _ => None,
        }
    };
    let arguments = part("args").unwrap_or_default();
    let result = part("result");
    let name = match field.name() {
        "mcp_tool_call" => "CallMcpTool",
        "read_mcp_resource_tool_call" => "FetchMcpResource",
        "update_todos_tool_call" => "TodoWrite",
        "sem_search_tool_call" => "SemanticSearch",
        "edit_tool_call" => edit_tool(&arguments, result.as_deref().unwrap_or_default()),
        _ => {
            let kind = selected.descriptor();
            let name = kind.name();
            return finish(
                name.strip_suffix("ToolCall").unwrap_or(name),
                arguments,
                result,
            );
        }
    };
    finish(name, arguments, result)
}

fn finish(name: &str, arguments: String, result: Option<String>) -> Option<Shape> {
    (!name.is_empty()).then(|| Shape {
        name: name.into(),
        arguments: if arguments.is_empty() {
            "{}".into()
        } else {
            arguments
        },
        result,
    })
}

/// Edits and whole-file writes share one kind of call. A result that shows what
/// changed means an edit; otherwise new content means a write.
fn edit_tool(arguments: &str, result: &str) -> &'static str {
    let parsed = |json: &str| serde_json::from_str::<Json>(json).unwrap_or_default();
    let result = parsed(result);
    let structured = result["success"].as_object().is_some_and(|success| {
        ["beforeFullFileContent", "diffString"]
            .iter()
            .any(|key| success.contains_key(*key))
    });
    if !structured && parsed(arguments).get("streamContent").is_some() {
        "Write"
    } else {
        "Edit"
    }
}

/// The model's side of a call, finished or not.
fn descriptor(id: &str, shape: &Shape) -> ToolCall {
    ToolCall {
        id: id.into(),
        call_type: "function".into(),
        function: ToolFunction {
            name: shape.name.clone(),
            arguments: shape.arguments.clone(),
        },
        ..Default::default()
    }
}

/// The assistant message that made a call.
pub fn tool_call_descriptor(id: &str, call: &agent::ToolCall) -> Option<Message> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let mut replayed = message("assistant", "");
    replayed.tool_calls.push(descriptor(id, &shape(call)?));
    Some(replayed)
}

/// The tool's answer to a finished call.
pub fn tool_result_message(id: &str, call: &agent::ToolCall) -> Option<Message> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let shape = shape(call)?;
    let mut content = shape.result?;
    if let Some(agent::tool_call::Tool::ReadLintsToolCall(lints)) = &call.tool
        && let Some(notice) = unchecked_paths(lints)
    {
        content.push_str("\n\n");
        content.push_str(&notice);
    }
    let mut replayed = message("tool", content);
    replayed.tool_call_id = id.into();
    replayed.name = shape.name;
    Some(replayed)
}

/// Both messages of a finished call.
pub fn tool_call_messages(id: &str, call: &agent::ToolCall) -> Option<[Message; 2]> {
    Some([
        tool_call_descriptor(id, call)?,
        tool_result_message(id, call)?,
    ])
}

/// The client checks one path for each `ReadLints` call, however many were
/// asked for. Unless told, the model takes the others to be clean.
fn unchecked_paths(call: &agent::ReadLintsToolCall) -> Option<String> {
    let Some(agent::read_lints_tool_result::Result::Success(success)) =
        call.result.as_ref()?.result.as_ref()
    else {
        return None;
    };
    let mut checked: Vec<&str> = Vec::new();
    for file in &success.file_diagnostics {
        let path = file.path.trim();
        if !path.is_empty() && !checked.contains(&path) {
            checked.push(path);
        }
    }
    let mut unchecked: Vec<&str> = Vec::new();
    for path in call.args.iter().flat_map(|args| &args.paths) {
        let path = path.trim();
        if !path.is_empty() && !checked.contains(&path) && !unchecked.contains(&path) {
            unchecked.push(path);
        }
    }
    if unchecked.is_empty() {
        return None;
    }
    let checked = match checked.join(", ") {
        none if none.is_empty() => "no path".into(),
        some => some,
    };
    Some(format!(
        "[Only {checked} was checked; ReadLints reads one path per call. Not checked: {}. Call ReadLints again for each unchecked path.]",
        unchecked.join(", ")
    ))
}

/// A step of a turn recorded before tool calls were replayed as such.
pub fn legacy_step_messages(step: &agent::ConversationStep) -> Option<Message> {
    use agent::conversation_step::Message as Step;

    let text = match step.message.as_ref()? {
        Step::AssistantMessage(said) => said.text.trim().to_string(),
        Step::ThinkingMessage(thought) => match thought.text.trim() {
            "" => String::new(),
            text => format!("<thinking>\n{text}\n</thinking>"),
        },
        Step::ToolCall(call) => match proto_json(call).as_str() {
            "" => String::new(),
            json => format!("<tool_call>\n{json}\n</tool_call>"),
        },
    };
    (!text.is_empty()).then(|| message("assistant", text))
}
