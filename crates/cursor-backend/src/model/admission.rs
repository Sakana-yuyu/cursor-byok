//! Which tools were actually offered to the provider.
//!
//! A tool whose schema is unusable is left out of the request, and a provider
//! may only call a tool that was left in.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::tool_params::function_name;
use super::types::StreamError;

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 2048;
/// Bounds the work one schema can cause; MCP servers supply these.
const MAX_REQUIRED: usize = 1024;

#[derive(Debug, Clone, Default)]
pub struct ToolAdmission {
    /// Provider function name to the name the tool is dispatched under.
    names: HashMap<String, String>,
    pub admitted: usize,
    pub quarantined: usize,
    hosted_image: bool,
}

impl ToolAdmission {
    /// Whether the hosted image tool was offered.
    pub fn allows_hosted_image(&self) -> bool {
        self.hosted_image
    }

    pub fn resolve(&self, provider_name: &str) -> Option<&str> {
        self.names.get(provider_name.trim()).map(String::as_str)
    }

    fn admit(&mut self, name: &str, schema_ok: bool) -> bool {
        if name.is_empty() || !schema_ok || self.names.contains_key(name) {
            self.quarantined += 1;
            return false;
        }
        self.names.insert(name.to_string(), name.to_string());
        self.admitted += 1;
        true
    }
}

pub fn validate_schema(schema: &Value) -> Result<(), &'static str> {
    walk(schema, 0, &mut 0)
}

fn walk(value: &Value, depth: usize, nodes: &mut usize) -> Result<(), &'static str> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("schema exceeds structural limits");
    }
    match value {
        Value::Object(node) => walk_object(node, depth, nodes),
        Value::Array(items) => items.iter().try_for_each(|v| walk(v, depth + 1, nodes)),
        _ => Err("schema must be an object"),
    }
}

fn walk_object(
    node: &Map<String, Value>,
    depth: usize,
    nodes: &mut usize,
) -> Result<(), &'static str> {
    if let Some(properties) = node.get("properties") {
        let properties = properties
            .as_object()
            .ok_or("schema properties must be an object")?;
        for child in properties.values() {
            walk(child, depth + 1, nodes)?;
        }
    }
    if let Some(required) = node.get("required").filter(|v| !v.is_null()) {
        let required = required
            .as_array()
            .ok_or("schema required must be an array")?;
        if required.len() > MAX_REQUIRED {
            return Err("schema required exceeds structural limits");
        }
        let mut seen = HashSet::new();
        for item in required {
            let name = item
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .ok_or("schema required entries must be non-empty strings")?;
            if !seen.insert(name) {
                return Err("schema required contains duplicate properties");
            }
        }
    }
    match node.get("items") {
        None | Some(Value::Null) => {}
        Some(items @ (Value::Object(_) | Value::Array(_))) => walk(items, depth + 1, nodes)?,
        Some(_) => return Err("schema items must be an object or array"),
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(child) = node.get(key) {
            let entries = child
                .as_array()
                .ok_or("schema combinator must be an array")?;
            for entry in entries {
                walk(entry, depth + 1, nodes)?;
            }
        }
    }
    Ok(())
}

/// Removes unusable entries from `body.tools`.
pub fn admit_anthropic(body: &mut Value) -> Result<ToolAdmission, StreamError> {
    let mut admission = ToolAdmission::default();
    let Some(body) = body.as_object_mut() else {
        return Ok(admission);
    };
    let Some(tools) = body.get_mut("tools") else {
        return Ok(admission);
    };
    let tools = tools
        .as_array_mut()
        .ok_or_else(|| StreamError::ToolAdmission("anthropic tools must be an array".into()))?;
    tools.retain(|tool| {
        let Some(tool) = tool.as_object() else {
            admission.quarantined += 1;
            return false;
        };
        let schema_ok = tool
            .get("input_schema")
            .is_some_and(|schema| !schema.is_null() && validate_schema(schema).is_ok());
        admission.admit(function_name(tool), schema_ok)
    });
    if tools.is_empty() {
        body.remove("tools");
    }
    Ok(admission)
}

/// Removes unusable function tools from `body.tools` and points `tool_choice`
/// at what is left. `sources` maps names the provider sees to the names the
/// tools are dispatched under, where they differ.
pub fn admit_openai(
    body: &mut Map<String, Value>,
    sources: &HashMap<String, String>,
) -> Result<ToolAdmission, StreamError> {
    let rejected = |reason: &str| StreamError::ToolAdmission(reason.into());
    let mut admission = ToolAdmission::default();
    let mut emptied = false;
    if let Some(tools) = body.get_mut("tools") {
        let tools = tools
            .as_array_mut()
            .ok_or_else(|| rejected("provider tools must be an array"))?;
        tools.retain_mut(|tool| {
            if tool["type"].as_str().map(str::trim) == Some("image_generation") {
                admission.hosted_image = true;
                return true;
            }
            let admitted = admit_function(&mut admission, tool);
            admission.quarantined += usize::from(!admitted);
            admitted
        });
        emptied = tools.is_empty();
    }
    for (provider, source) in &mut admission.names {
        if let Some(original) = sources.get(provider) {
            source.clone_from(original);
        }
    }
    if emptied {
        body.remove("tools");
        body.remove("parallel_tool_calls");
    }

    match body.get_mut("tool_choice") {
        None | Some(Value::Null) => {}
        Some(Value::String(choice)) => match choice.trim() {
            "" | "auto" | "none" => {}
            "required" if admission.admitted > 0 => {}
            "required" => return Err(rejected("required tool choice has no admitted tools")),
            _ => return Err(rejected("invalid tool choice")),
        },
        Some(Value::Object(choice))
            if choice.get("type").and_then(Value::as_str).map(str::trim) == Some("function") =>
        {
            let shape = if choice.get("function").is_some_and(Value::is_object) {
                choice.get_mut("function").and_then(Value::as_object_mut)
            } else {
                Some(choice)
            };
            let shape = shape.ok_or_else(|| rejected("invalid named tool choice"))?;
            let name = function_name(shape).to_string();
            if name.is_empty() {
                return Err(rejected("named tool choice is missing a name"));
            }
            let provider = admission
                .names
                .iter()
                .find(|(provider, source)| **source == name || **provider == name)
                .map(|(provider, _)| provider.clone())
                .ok_or_else(|| rejected("named tool choice is not admitted"))?;
            shape.insert("name".into(), provider.into());
        }
        Some(_) => return Err(rejected("invalid named tool choice")),
    }
    if emptied
        && body
            .get("tool_choice")
            .is_some_and(|choice| choice != "none")
    {
        body.remove("tool_choice");
    }
    Ok(admission)
}

fn admit_function(admission: &mut ToolAdmission, tool: &mut Value) -> bool {
    let Some(tool) = tool.as_object_mut() else {
        return false;
    };
    if tool.get("type").and_then(Value::as_str).map(str::trim) != Some("function") {
        return false;
    }
    let tool_strict = tool.get("strict").cloned();
    let nested = tool.get("function").is_some_and(Value::is_object);
    let shape = if nested {
        match tool.get_mut("function") {
            Some(Value::Object(function)) => function,
            _ => return false,
        }
    } else {
        &mut *tool
    };
    let name = function_name(shape).to_string();
    if name.is_empty() || admission.names.contains_key(&name) {
        return false;
    }
    if shape.get("parameters").is_none_or(Value::is_null) {
        shape.insert(
            "parameters".into(),
            serde_json::json!({ "type": "object", "properties": {}, "required": [] }),
        );
    }
    let strict = match shape.get("strict").or(tool_strict.as_ref()) {
        None => false,
        Some(Value::Bool(strict)) => *strict,
        Some(_) => return false,
    };
    let parameters = &shape["parameters"];
    if validate_schema(parameters).is_err() {
        return false;
    }
    // Relays accept a loose schema marked strict; OpenAI itself would reject
    // the request, so the flag is dropped and the tool kept.
    if strict && !is_closed_schema(parameters) {
        shape.remove("strict");
        if nested {
            tool.remove("strict");
        }
    }
    admission.names.insert(name.clone(), name);
    admission.admitted += 1;
    true
}

/// What OpenAI strict mode requires of a schema.
fn is_closed_schema(schema: &Value) -> bool {
    let (Some(properties), Some(required)) = (
        schema["properties"].as_object(),
        schema["required"].as_array(),
    ) else {
        return false;
    };
    let names: Option<HashSet<&str>> = required
        .iter()
        .map(|item| item.as_str().filter(|name| !name.trim().is_empty()))
        .collect();
    schema["type"].as_str().map(str::trim) == Some("object")
        && schema["additionalProperties"] == false
        && required.len() == properties.len()
        && names.is_some_and(|names| properties.keys().all(|key| names.contains(key.as_str())))
}

/// Removes unusable entries from `body.tools[].functionDeclarations`.
pub fn admit_gemini(body: &mut Value) -> Result<ToolAdmission, StreamError> {
    let mut admission = ToolAdmission::default();
    let Some(tools) = body.get_mut("tools") else {
        return Ok(admission);
    };
    let groups = tools
        .as_array_mut()
        .ok_or_else(|| StreamError::ToolAdmission("gemini tools must be an array".into()))?;
    for group in groups.iter_mut() {
        let Some(Value::Array(declarations)) = group.get_mut("functionDeclarations") else {
            continue;
        };
        declarations.retain(|declaration| {
            let Some(declaration) = declaration.as_object() else {
                admission.quarantined += 1;
                return false;
            };
            let schema_ok = declaration
                .get("parametersJsonSchema")
                .filter(|schema| !schema.is_null())
                .is_none_or(|schema| validate_schema(schema).is_ok());
            admission.admit(function_name(declaration), schema_ok)
        });
        if declarations.is_empty()
            && let Some(group) = group.as_object_mut()
        {
            group.remove("functionDeclarations");
        }
    }
    // Nothing is left to say for a group that held only rejected declarations.
    groups.retain(|group| !group.as_object().is_some_and(Map::is_empty));
    if groups.is_empty()
        && let Some(body) = body.as_object_mut()
    {
        body.remove("tools");
    }
    Ok(admission)
}
