//! The request side of XML tool calling: the tool catalogue goes into the
//! system prompt and earlier calls and results become plain text.
//!
//! The counterpart of [`super::xml_tool_calls`]. The same history must always
//! render to the same bytes, or the provider's prefix cache misses.

use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use super::go_json;
use super::tool_params::{function_name, normalize_descriptor};
use super::types::{ContentPart, Message, ToolCall};

pub const MODE: &str = "xml_prompt";

const RESULT_CLOSE: &str = "</tool_result";
const INSTRUCTIONS: &str = r#"# Tool Use

You can call tools by emitting tool call blocks in your reply text.

Format:
<tool_call>{"name":"TOOL_NAME","arguments":{"PARAM":"VALUE"}}</tool_call>

Rules:
- "arguments" MUST be a raw JSON object matching the tool's parameters schema. Never wrap it in a string and never XML-escape its content.
- You may emit multiple consecutive <tool_call> blocks in one reply to make multiple calls; they execute in order.
- After tool calls are executed, results arrive as <tool_result name="TOOL">...</tool_result> blocks in the next user message.
- Never emit <tool_result> blocks yourself; results are provided by the system only.
- When you do not need tools, reply with plain text only.

Available tools:"#;

fn join(left: &str, right: &str) -> String {
    if left.trim().is_empty() {
        right.into()
    } else if right.trim().is_empty() {
        left.into()
    } else {
        format!("{left}\n{right}")
    }
}

/// Rewrites calls and results as text. Adjacent results share one user turn.
pub fn text_messages(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut collecting = false;
    for message in messages {
        if message.role == "tool" {
            push_result(&mut out, message, collecting);
            collecting = true;
            continue;
        }
        collecting = false;
        let mut message = message.clone();
        if message.role == "assistant" && !message.tool_calls.is_empty() {
            message.content = join(&message.content, &render_calls(&message.tool_calls));
            message.tool_calls.clear();
        }
        out.push(message);
    }
    out
}

fn push_result(out: &mut Vec<Message>, message: &Message, collecting: bool) {
    let block = format!(
        "<tool_result name=\"{}\">{}</tool_result>",
        message.name.trim(),
        escape_result(&message.content)
    );
    if !collecting {
        out.push(Message {
            role: "user".into(),
            ..Default::default()
        });
    }
    let Some(carrier) = out.last_mut() else {
        return;
    };
    let previous = std::mem::take(&mut carrier.content);
    carrier.content = join(&previous, &block);
    carrier
        .content_parts
        .extend(message.content_parts.iter().cloned());
    // With an image the builder reads only the parts, so the text must be one.
    if !carrier.content_parts.iter().any(|p| p.kind() == "image") {
        return;
    }
    match carrier.content_parts.first_mut() {
        Some(first) if first.part_type == "text" && first.text == previous => {
            first.text.clone_from(&carrier.content);
        }
        _ => {
            let text = ContentPart {
                part_type: "text".into(),
                text: carrier.content.clone(),
                image: None,
            };
            carrier.content_parts.insert(0, text);
        }
    }
}

/// Keeps a result from closing its own block early.
fn escape_result(content: &str) -> String {
    // ASCII lowering keeps byte offsets.
    let lower = content.to_ascii_lowercase();
    let mut out = String::with_capacity(content.len());
    let mut copied = 0;
    for (at, _) in lower.match_indices(RESULT_CLOSE) {
        out.push_str(&content[copied..at]);
        out.push_str("<\\/tool_result");
        copied = at + RESULT_CLOSE.len();
    }
    out.push_str(&content[copied..]);
    out
}

fn render_calls(calls: &[ToolCall]) -> String {
    calls
        .iter()
        .map(|call| {
            format!(
                "<tool_call>{{\"name\":{},\"arguments\":{}}}</tool_call>\n",
                quoted(call.function.name.trim()),
                compact(&call.function.arguments)
            )
        })
        .collect()
}

fn quoted(text: &str) -> String {
    go_json::encode(&Value::String(text.into()))
}

/// Removes the insignificant whitespace and changes nothing else.
fn compact(arguments: &str) -> String {
    let arguments = arguments.trim();
    if arguments.is_empty() {
        return "{}".into();
    }
    if serde_json::from_str::<&RawValue>(arguments).is_err() {
        return quoted(arguments);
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
        out.push(c);
    }
    out
}

fn shape(tool: &Map<String, Value>) -> &Map<String, Value> {
    tool.get("function")
        .and_then(Value::as_object)
        .unwrap_or(tool)
}

/// The declared tools by name, cleaned and without repeats.
fn declared(tools: &[String]) -> Option<Vec<(String, Map<String, Value>)>> {
    let mut declared: Vec<(String, Map<String, Value>)> = Vec::new();
    for raw in tools {
        let tool: Option<Map<String, Value>> = serde_json::from_str(raw).ok()?;
        let Some(mut tool) = tool else { continue };
        if !normalize_descriptor(&mut tool) {
            continue;
        }
        let name = function_name(shape(&tool)).trim().to_string();
        if !name.is_empty() && declared.iter().all(|(other, _)| *other != name) {
            declared.push((name, tool));
        }
    }
    Some(declared)
}

/// The names the response scanner accepts.
pub fn tool_names(tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|raw| serde_json::from_str::<Map<String, Value>>(raw).ok())
        .map(|tool| function_name(shape(&tool)).trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

/// The instructions and one line per tool, sorted by name; `None` without any.
pub fn catalog(tools: &[String]) -> Option<String> {
    let mut declared = declared(tools)?;
    if declared.is_empty() {
        return None;
    }
    declared.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = format!("{INSTRUCTIONS}\n<tools>\n");
    for (name, tool) in declared {
        let source = shape(&tool);
        let mut line = json!({ "name": name });
        if let Some(description) = source.get("description").and_then(Value::as_str)
            && !description.trim().is_empty()
        {
            line["description"] = description.trim().into();
        }
        line["parameters"] = match source.get("parameters") {
            Some(parameters) if !parameters.is_null() => parameters.clone(),
            _ => json!({ "type": "object", "properties": {} }),
        };
        out.push_str(&go_json::encode(&line));
        out.push('\n');
    }
    out.push_str("</tools>");
    Some(out)
}

/// Adds the catalogue to the first system message, or makes one.
pub fn add_catalog(messages: &mut Vec<Value>, catalog: String) {
    let system = messages
        .iter_mut()
        .find(|m| m["role"].as_str().map(str::trim) == Some("system"));
    let Some(system) = system else {
        messages.insert(0, json!({ "role": "system", "content": catalog }));
        return;
    };
    match &mut system["content"] {
        Value::Array(parts) => parts.push(json!({ "type": "text", "text": catalog })),
        content => {
            let text = join(content.as_str().unwrap_or_default(), &catalog);
            *content = text.into();
        }
    }
}
