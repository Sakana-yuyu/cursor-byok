//! Gives the model the MCP tools of a conversation as ordinary function
//! tools, and turns a call of one back into `CallMcpTool`.

use std::collections::{BTreeSet, HashSet};

use cursor_proto::agent::v1::McpToolDefinition;
use prost_types::value::Kind;
use serde_json::{Map, Value, json};

use crate::bridge::ToolInvocation;
use crate::model::go_json;
use crate::tool_catalog::is_known_built_in;

/// What Go's `structpb.Value.AsInterface` gives, as JSON; `None` for a number
/// JSON cannot write.
fn plain(value: &prost_types::Value) -> Option<Value> {
    Some(match value.kind.as_ref()? {
        Kind::NullValue(_) => Value::Null,
        Kind::BoolValue(flag) => Value::Bool(*flag),
        Kind::NumberValue(n) => Value::Number(serde_json::Number::from_f64(*n)?),
        Kind::StringValue(text) => Value::String(text.clone()),
        Kind::ListValue(list) => {
            Value::Array(list.values.iter().map(plain).collect::<Option<_>>()?)
        }
        Kind::StructValue(fields) => Value::Object(
            fields
                .fields
                .iter()
                .map(|(k, v)| Some((k.clone(), plain(v)?)))
                .collect::<Option<Map<_, _>>>()?,
        ),
    })
}

/// The function tool for one MCP tool, as the compact JSON text the provider
/// request carries.
pub fn build_provider_tool(definition: &McpToolDefinition) -> Result<String, String> {
    let mut parameters = json!({"type": "object", "properties": {}});
    if let Some(schema) = &definition.input_schema
        && let Some(Kind::StructValue(_)) = &schema.kind
    {
        parameters = plain(schema).ok_or_else(|| {
            format!(
                "encode MCP provider tool {:?}: unsupported value",
                definition.name
            )
        })?;
    }
    let descriptor = json!({
        "type": "function",
        "function": {
            "name": definition.name.trim(),
            "description": definition.description.trim(),
            "parameters": parameters,
        },
    });
    Ok(go_json::encode(&descriptor))
}

/// The name in a tool descriptor's `function.name`.
pub fn extract_tool_name(raw: &str) -> Result<String, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("decode tool descriptor failed: {e}"))?;
    let object = match &value {
        Value::Object(map) => Some(map),
        Value::Null => None,
        _ => return Err("decode tool descriptor failed: not an object".into()),
    };
    // Go matches the keys of a struct without regard to case.
    let find = |map: &Map<String, Value>, key: &str| -> Option<Value> {
        map.get(key)
            .or_else(|| {
                map.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v)
            })
            .cloned()
    };
    let function = object.and_then(|map| find(map, "function"));
    let name = match function {
        None | Some(Value::Null) => String::new(),
        Some(Value::Object(map)) => match find(&map, "name") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text,
            Some(_) => return Err("decode tool descriptor failed: name is not a string".into()),
        },
        Some(_) => return Err("decode tool descriptor failed: function is not an object".into()),
    };
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("tool descriptor name is required".into());
    }
    Ok(name)
}

/// The tools of `base` and then the MCP tools whose names are new, and how
/// many were added.
pub fn append_tools(
    base: &[String],
    definitions: &[McpToolDefinition],
) -> Result<(Vec<String>, usize), String> {
    if definitions.is_empty() {
        return Ok((base.to_vec(), 0));
    }
    let mut seen: HashSet<String> = HashSet::new();
    for raw in base {
        seen.insert(extract_tool_name(raw)?);
    }
    let mut result = base.to_vec();
    let mut added = 0;
    for definition in definitions {
        let name = definition.name.trim();
        if name.is_empty() || is_known_built_in(name) || seen.contains(name) {
            continue;
        }
        result.push(build_provider_tool(definition)?);
        seen.insert(name.to_string());
        added += 1;
    }
    Ok((result, added))
}

/// Names of the MCP tools, without those that are built in.
pub fn tool_name_set(definitions: &[McpToolDefinition]) -> BTreeSet<String> {
    definitions
        .iter()
        .map(|d| d.name.trim())
        .filter(|name| !name.is_empty() && !is_known_built_in(name))
        .map(str::to_string)
        .collect()
}

/// A call of an MCP tool by its own name becomes `CallMcpTool` with the
/// server and tool name; the flag says whether it was one.
pub fn rewrite_invocation(
    definitions: &[McpToolDefinition],
    mut invocation: ToolInvocation,
) -> Result<(ToolInvocation, bool), String> {
    let name = invocation.name.trim().to_string();
    if name.is_empty() || is_known_built_in(&name) {
        return Ok((invocation, false));
    }
    let Some(definition) = definitions.iter().find(|d| d.name.trim() == name) else {
        return Ok((invocation, false));
    };
    let arguments = if invocation.arguments.is_empty() {
        Value::Object(Map::new())
    } else {
        match serde_json::from_str::<Value>(&invocation.arguments) {
            // Go reads `null` into a map as nothing, which it writes as `null`.
            Ok(value @ (Value::Object(_) | Value::Null)) => value,
            _ => return Err(format!("decode MCP tool {name:?} arguments: invalid")),
        }
    };
    let tool_name = [definition.tool_name.trim(), definition.name.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    let payload = json!({
        "server": definition.provider_identifier.trim(),
        "toolName": tool_name,
        "arguments": arguments,
    });
    invocation.name = "CallMcpTool".into();
    invocation.arguments = go_json::encode(&payload);
    Ok((invocation, true))
}
