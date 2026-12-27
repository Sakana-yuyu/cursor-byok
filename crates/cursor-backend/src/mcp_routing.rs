//! Which of a conversation's tools are MCP tools, and how a call to one is
//! sent on: as a `CallMcpTool` call naming the server and the tool.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::delegated_tools::Invocation;
use crate::go_fmt::quoted;
use crate::history::ConversationFile;
use crate::model::go_json;
use crate::tool_catalog::is_known_built_in;

/// The names of the conversation's MCP tools, built-in names left out.
pub fn tool_name_set(conversation: &ConversationFile) -> Result<BTreeSet<String>, String> {
    let definitions = conversation.mcp_tool_definitions()?;
    Ok(definitions
        .iter()
        .map(|definition| definition.name.trim())
        .filter(|name| !name.is_empty() && !is_known_built_in(name))
        .map(str::to_string)
        .collect())
}

/// The arguments as Go reads them into a map, with its messages for what is
/// not an object.
fn decode_arguments(args_json: &str) -> Result<Value, String> {
    if args_json.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    match serde_json::from_str::<Value>(args_json) {
        Ok(Value::Object(map)) => Ok(Value::Object(map)),
        // Reading `null` into a map leaves it nil, which is written as `null`.
        Ok(Value::Null) => Ok(Value::Null),
        Ok(other) => {
            let kind = match other {
                Value::Array(_) => "array",
                Value::String(_) => "string",
                Value::Bool(_) => "bool",
                _ => "number",
            };
            Err(format!(
                "json: cannot unmarshal {kind} into Go value of type map[string]interface {{}}"
            ))
        }
        Err(error) if error.is_eof() => Err("unexpected end of JSON input".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

/// A call to an MCP tool rewritten as a `CallMcpTool` call; the flag says
/// whether it was. Anything that is not the conversation's MCP tool is
/// returned as it came.
pub fn rewrite_invocation(
    conversation: &ConversationFile,
    invocation: &Invocation,
) -> Result<(Invocation, bool), String> {
    let name = invocation.tool_name.trim();
    if name.is_empty() || is_known_built_in(name) {
        return Ok((invocation.clone(), false));
    }
    let definitions = conversation.mcp_tool_definitions()?;
    for definition in &definitions {
        if definition.name.trim() != name {
            continue;
        }
        let arguments = decode_arguments(&invocation.args_json)
            .map_err(|error| format!("decode MCP tool {} arguments: {error}", quoted(name)))?;
        let tool_name = [&definition.tool_name, &definition.name]
            .into_iter()
            .map(|text| text.trim())
            .find(|text| !text.is_empty())
            .unwrap_or("");
        let mut payload = Map::new();
        payload.insert(
            "server".into(),
            Value::String(definition.provider_identifier.trim().to_string()),
        );
        payload.insert("toolName".into(), Value::String(tool_name.to_string()));
        payload.insert("arguments".into(), arguments);
        let mut routed = invocation.clone();
        routed.tool_name = "CallMcpTool".to_string();
        routed.args_json = go_json::encode(&Value::Object(payload));
        return Ok((routed, true));
    }
    Ok((invocation.clone(), false))
}

/// A prost value as the plain JSON Go's `AsInterface` gives.
fn plain(value: &prost_types::Value) -> Value {
    use prost_types::value::Kind;
    match &value.kind {
        None | Some(Kind::NullValue(_)) => Value::Null,
        Some(Kind::NumberValue(number)) => serde_json::Number::from_f64(*number)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Some(Kind::StringValue(text)) => Value::String(text.clone()),
        Some(Kind::BoolValue(flag)) => Value::Bool(*flag),
        Some(Kind::StructValue(map)) => Value::Object(
            map.fields
                .iter()
                .map(|(key, item)| (key.clone(), plain(item)))
                .collect(),
        ),
        Some(Kind::ListValue(list)) => Value::Array(list.values.iter().map(plain).collect()),
    }
}

/// How an MCP tool is offered to a provider: a function whose parameters are
/// the tool's input schema, or an empty object schema if it has no object.
pub fn provider_tool(definition: &cursor_proto::agent::v1::McpToolDefinition) -> String {
    let mut parameters = serde_json::json!({"type": "object", "properties": {}});
    if let Some(schema) = &definition.input_schema
        && let Some(prost_types::value::Kind::StructValue(_)) = &schema.kind
    {
        parameters = plain(schema);
    }
    go_json::encode(&serde_json::json!({
        "type": "function",
        "function": {
            "name": definition.name.trim(),
            "description": definition.description.trim(),
            "parameters": parameters,
        },
    }))
}

/// The name a tool descriptor goes by.
fn descriptor_name(raw: &str) -> Result<String, String> {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Function {
        name: String,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Wrapper {
        function: Function,
    }
    let wrapper: Wrapper = serde_json::from_str(raw)
        .map_err(|error| format!("decode tool descriptor failed: {error}"))?;
    let name = wrapper.function.name.trim();
    if name.is_empty() {
        return Err("tool descriptor name is required".into());
    }
    Ok(name.to_owned())
}

/// The tools a provider is offered: `base`, then the conversation's MCP tools
/// that no earlier tool is called the same as. Also how many were added.
pub fn append_provider_tools(
    base: &[String],
    conversation: &ConversationFile,
) -> Result<(Vec<String>, usize), String> {
    let definitions = conversation.mcp_tool_definitions()?;
    if definitions.is_empty() {
        return Ok((base.to_vec(), 0));
    }
    let mut seen = BTreeSet::new();
    for raw in base {
        seen.insert(descriptor_name(raw)?);
    }
    let mut result = base.to_vec();
    let mut added = 0;
    for definition in &definitions {
        let name = definition.name.trim();
        if name.is_empty() || is_known_built_in(name) || seen.contains(name) {
            continue;
        }
        seen.insert(name.to_owned());
        result.push(provider_tool(definition));
        added += 1;
    }
    Ok((result, added))
}
