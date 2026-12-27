//! Tool parameter schemas cleaned up before a request is sent.
//!
//! Strict gateways reject some keywords outright. What is removed is kept as a
//! note in `description`. The result depends only on the input, so identical
//! requests stay identical and provider prefix caches keep working.

use serde_json::{Map, Value, json};

use super::go_json;

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 2048;
const NOTE_PREFIX: &str = "[schema-constraint]";

/// Annotations no provider validates against.
const ALWAYS_STRIPPED: [&str; 5] = ["$schema", "$id", "$comment", "examples", "default"];
/// Assertions that backends behind relays generally do not support.
const RELAY_STRIPPED: [&str; 2] = ["format", "pattern"];

#[derive(Debug, Clone, Copy)]
pub struct SchemaPolicy {
    /// A third-party compatible channel.
    pub relay: bool,
    /// OpenAI strict mode: closed objects with every property required.
    pub strict: bool,
    /// Gemini spells "may be null" as `nullable: true`.
    pub nullable_field: bool,
}

impl SchemaPolicy {
    /// `kind` is the channel's compatibility kind.
    pub fn for_kind(kind: &str) -> Self {
        Self {
            relay: !kind.is_empty(),
            strict: false,
            nullable_field: false,
        }
    }

    pub fn gemini() -> Self {
        Self {
            relay: true,
            strict: false,
            nullable_field: true,
        }
    }
}

/// Cleans a schema in place. Oversized schemas are only partly cleaned.
pub fn normalize(policy: SchemaPolicy, schema: &mut Value) {
    walk(policy, schema, 0, &mut 0);
}

fn walk(policy: SchemaPolicy, value: &mut Value, depth: usize, nodes: &mut usize) {
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return;
    }
    match value {
        Value::Object(node) => {
            *nodes += 1;
            collapse_nullable(policy, node);
            if policy.strict {
                close_object(node);
            }
            strip(policy, node);
            for key in [
                "properties",
                "additionalProperties",
                "items",
                "prefixItems",
                "allOf",
                "anyOf",
                "oneOf",
                "not",
                "$defs",
                "definitions",
            ] {
                let Some(child) = node.get_mut(key) else {
                    continue;
                };
                if key != "properties" {
                    walk(policy, child, depth + 1, nodes);
                    continue;
                }
                // Property names are data, not keywords.
                if let Value::Object(properties) = child {
                    for property in properties.values_mut() {
                        walk(policy, property, depth + 1, nodes);
                    }
                }
            }
        }
        Value::Array(items) => {
            *nodes += 1;
            for item in items {
                walk(policy, item, depth + 1, nodes);
            }
        }
        _ => {}
    }
}

/// `type: ["string", "null"]` becomes `type: "string"` with a note.
fn collapse_nullable(policy: SchemaPolicy, node: &mut Map<String, Value>) {
    let Some(Value::Array(types)) = node.get("type") else {
        return;
    };
    let Some(names) = types.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
        return;
    };
    let others: Vec<&str> = names.iter().copied().filter(|n| *n != "null").collect();
    let ([only], true) = (others.as_slice(), others.len() < names.len()) else {
        return;
    };
    let only = only.to_string();
    let note = format!(
        "nullable: 原 type 联合 {} 折叠为 {only}，该参数可为 null",
        go_json::encode(&node["type"])
    );
    node.insert("type".into(), Value::String(only));
    if policy.nullable_field {
        node.insert("nullable".into(), Value::Bool(true));
    }
    append_notes(node, &[note]);
}

fn close_object(node: &mut Map<String, Value>) {
    if node.get("type").and_then(Value::as_str).map(str::trim) != Some("object") {
        return;
    }
    let originally_required: Vec<String> = node
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(String::from))
        .collect();
    let Some(Value::Object(properties)) = node.get_mut("properties") else {
        return;
    };
    if properties.is_empty() {
        return;
    }
    let mut names: Vec<String> = properties.keys().cloned().collect();
    names.sort();
    for (name, property) in properties.iter_mut() {
        if property.is_object() && !originally_required.contains(name) {
            // The documented way to express an optional field.
            *property = json!({ "anyOf": [property.take(), { "type": "null" }] });
        }
    }
    node.insert("additionalProperties".into(), Value::Bool(false));
    node.insert("required".into(), json!(names));
}

fn strip(policy: SchemaPolicy, node: &mut Map<String, Value>) {
    let mut stripped: Vec<String> = node
        .iter()
        .filter(|(key, value)| {
            let key = key.as_str();
            ALWAYS_STRIPPED.contains(&key)
                || (policy.relay && RELAY_STRIPPED.contains(&key))
                || (key == "format" && value.as_str().map(str::trim) == Some("uri"))
        })
        .map(|(key, _)| key.clone())
        .collect();
    if stripped.is_empty() {
        return;
    }
    stripped.sort();
    let notes: Vec<String> = stripped
        .iter()
        .filter_map(|key| {
            let value = node.remove(key)?;
            Some(format!("{key}: {}", go_json::encode(&value)))
        })
        .collect();
    append_notes(node, &notes);
}

/// A description that is not text is left alone.
fn append_notes(node: &mut Map<String, Value>, notes: &[String]) {
    let mut description = match node.get("description") {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            format!("{}\n", text.trim_end_matches('\n'))
        }
        _ => String::new(),
    };
    description.push_str(NOTE_PREFIX);
    description.push(' ');
    description.push_str(&notes.join("; "));
    node.insert("description".into(), Value::String(description));
}
