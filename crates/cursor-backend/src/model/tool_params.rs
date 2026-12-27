//! Makes tool descriptors acceptable to providers before they are converted.

use serde_json::{Map, Value, json};

use super::go_json;

/// Repairs a function tool's parameters. Returns false for anything that is
/// not a named function tool.
pub fn normalize_descriptor(tool: &mut Map<String, Value>) -> bool {
    match tool.get("type").and_then(Value::as_str).map(str::trim) {
        Some("function") => {}
        Some("") => {
            tool.insert("type".into(), "function".into());
        }
        _ => return false,
    }
    let shape = if tool.get("function").is_some_and(Value::is_object) {
        match tool.get_mut("function") {
            Some(Value::Object(function)) => function,
            _ => return false,
        }
    } else {
        tool
    };
    if function_name(shape).is_empty() {
        return false;
    }
    normalize_parameters(shape);
    true
}

/// Gives a function an object schema for its parameters.
pub(crate) fn normalize_parameters(shape: &mut Map<String, Value>) {
    match shape.get_mut("parameters") {
        Some(Value::Object(parameters)) => {
            parameters.entry("type").or_insert_with(|| "object".into());
            parameters.entry("properties").or_insert_with(|| json!({}));
            normalize_required(parameters);
        }
        _ => {
            shape.insert(
                "parameters".into(),
                json!({ "type": "object", "properties": {} }),
            );
        }
    }
}

pub(crate) fn function_name(shape: &Map<String, Value>) -> &str {
    shape
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// Every object schema gets a sorted `required` array: relays otherwise add
/// `required: null`, and an unstable order defeats prefix caching.
pub(crate) fn normalize_required(node: &mut Map<String, Value>) {
    let text = |key: &str| node.get(key).and_then(Value::as_str).map(str::trim);
    let uri = text("format") == Some("uri");
    let object = text("type") == Some("object");
    if uri {
        node.remove("format");
    }
    if node.get("required").is_some_and(Value::is_null)
        || (object && !node.contains_key("required"))
    {
        node.insert("required".into(), json!([]));
    }
    if let Some(Value::Array(required)) = node.get_mut("required")
        && required.len() > 1
    {
        let mut names: Vec<String> = required
            .iter()
            .map(|item| match item {
                Value::String(name) => name.clone(),
                other => go_json::encode(other),
            })
            .collect();
        names.sort();
        *required = names.into_iter().map(Value::String).collect();
    }
    node.values_mut().for_each(walk_required);
}

fn walk_required(value: &mut Value) {
    match value {
        Value::Object(node) => normalize_required(node),
        Value::Array(items) => items.iter_mut().for_each(walk_required),
        _ => {}
    }
}
