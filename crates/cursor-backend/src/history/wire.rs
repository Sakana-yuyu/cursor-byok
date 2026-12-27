//! The on-disk JSON, spelled as Go's `encoding/json` writes these types.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_proto::agent::v1::{McpToolDefinition, PlanRegistryEntry, TodoItem};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser};
use serde_json::{Value, value::RawValue};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

use crate::model::go_json;

/// A moment as Go's `time.Time` is written; the default is Go's zero time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub OffsetDateTime);

impl Default for Timestamp {
    fn default() -> Self {
        let first_day = Date::from_ordinal_date(1, 1).expect("1 January of year 1");
        Self(first_day.midnight().assume_utc())
    }
}

impl Timestamp {
    pub fn now() -> Self {
        Self(OffsetDateTime::now_utc())
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let text = self.0.format(&Rfc3339).map_err(ser::Error::custom)?;
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let at = OffsetDateTime::parse(&text, &Rfc3339).map_err(de::Error::custom)?;
        Ok(Self(at))
    }
}

pub(super) fn is_zero(value: &i64) -> bool {
    *value == 0
}

pub(super) fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Reads `null` as the empty value.
pub(super) fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Plan {
    #[serde(skip_serializing_if = "String::is_empty")]
    id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    path: String,
}

impl From<Plan> for PlanRegistryEntry {
    fn from(plan: Plan) -> Self {
        Self {
            id: plan.id,
            path: plan.path,
        }
    }
}

impl From<&PlanRegistryEntry> for Plan {
    fn from(plan: &PlanRegistryEntry) -> Self {
        Self {
            id: plan.id.clone(),
            path: plan.path.clone(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Todo {
    #[serde(skip_serializing_if = "String::is_empty")]
    id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    content: String,
    #[serde(skip_serializing_if = "is_zero_i32")]
    status: i32,
    #[serde(skip_serializing_if = "is_zero")]
    created_at: i64,
    #[serde(skip_serializing_if = "is_zero")]
    updated_at: i64,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_default")]
    dependencies: Vec<String>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

impl From<Todo> for TodoItem {
    fn from(todo: Todo) -> Self {
        Self {
            id: todo.id,
            content: todo.content,
            status: todo.status,
            created_at: todo.created_at,
            updated_at: todo.updated_at,
            dependencies: todo.dependencies,
        }
    }
}

impl From<&TodoItem> for Todo {
    fn from(todo: &TodoItem) -> Self {
        Self {
            id: todo.id.clone(),
            content: todo.content.clone(),
            status: todo.status,
            created_at: todo.created_at,
            updated_at: todo.updated_at,
            dependencies: todo.dependencies.clone(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Tool {
    #[serde(skip_serializing_if = "String::is_empty")]
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    provider_identifier: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    tool_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_schema: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_schema_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_schema_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    annotations_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta_json: Option<String>,
}

pub(super) fn write_plans<S: Serializer>(
    plans: &BTreeMap<String, PlanRegistryEntry>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(plans.iter().map(|(key, plan)| (key, Plan::from(plan))))
}

pub(super) fn read_plans<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, PlanRegistryEntry>, D::Error> {
    let plans: BTreeMap<String, Plan> = or_default(deserializer)?;
    Ok(plans
        .into_iter()
        .map(|(key, plan)| (key, plan.into()))
        .collect())
}

pub(super) fn write_todos<S: Serializer>(
    todos: &[TodoItem],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(todos.iter().map(Todo::from))
}

pub(super) fn read_todos<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<TodoItem>, D::Error> {
    let todos: Vec<Todo> = or_default(deserializer)?;
    Ok(todos.into_iter().map(TodoItem::from).collect())
}

pub(super) fn write_tools<S: Serializer>(
    tools: &[McpToolDefinition],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let tools = tools.iter().map(|tool| {
        let input_schema = match &tool.input_schema {
            Some(schema) => {
                let json = go_json::encode(&value_to_json(schema));
                Some(RawValue::from_string(json).map_err(ser::Error::custom)?)
            }
            None => None,
        };
        Ok(Tool {
            name: tool.name.clone(),
            provider_identifier: tool.provider_identifier.clone(),
            tool_name: tool.tool_name.clone(),
            description: tool.description.clone(),
            input_schema,
            input_schema_json: tool.input_schema_json.clone(),
            output_schema_json: tool.output_schema_json.clone(),
            annotations_json: tool.annotations_json.clone(),
            meta_json: tool.meta_json.clone(),
        })
    });
    let tools: Result<Vec<Tool>, S::Error> = tools.collect();
    tools?.serialize(serializer)
}

pub(super) fn read_tools<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<McpToolDefinition>, D::Error> {
    let tools: Vec<Tool> = or_default(deserializer)?;
    let tools = tools.into_iter().map(|tool| {
        let input_schema = match &tool.input_schema {
            Some(json) => {
                let value: Value = serde_json::from_str(json.get()).map_err(de::Error::custom)?;
                Some(json_to_value(value))
            }
            None => None,
        };
        Ok(McpToolDefinition {
            name: tool.name,
            provider_identifier: tool.provider_identifier,
            tool_name: tool.tool_name,
            description: tool.description,
            input_schema,
            input_schema_json: tool.input_schema_json,
            output_schema_json: tool.output_schema_json,
            annotations_json: tool.annotations_json,
            meta_json: tool.meta_json,
        })
    });
    tools.collect()
}

fn value_to_json(value: &prost_types::Value) -> Value {
    use prost_types::value::Kind;
    match &value.kind {
        None | Some(Kind::NullValue(_)) => Value::Null,
        Some(Kind::BoolValue(flag)) => Value::Bool(*flag),
        Some(Kind::NumberValue(number)) => Value::from(*number),
        Some(Kind::StringValue(text)) => Value::from(text.as_str()),
        Some(Kind::ListValue(list)) => list.values.iter().map(value_to_json).collect(),
        Some(Kind::StructValue(fields)) => Value::Object(
            fields
                .fields
                .iter()
                .map(|(key, value)| (key.clone(), value_to_json(value)))
                .collect(),
        ),
    }
}

fn json_to_value(value: Value) -> prost_types::Value {
    use prost_types::value::Kind;
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(flag) => Kind::BoolValue(flag),
        Value::Number(number) => Kind::NumberValue(number.as_f64().unwrap_or_default()),
        Value::String(text) => Kind::StringValue(text),
        Value::Array(items) => Kind::ListValue(prost_types::ListValue {
            values: items.into_iter().map(json_to_value).collect(),
        }),
        Value::Object(fields) => Kind::StructValue(prost_types::Struct {
            fields: fields
                .into_iter()
                .map(|(key, value)| (key, json_to_value(value)))
                .collect(),
        }),
    };
    prost_types::Value { kind: Some(kind) }
}

pub(super) fn write_bytes<S: Serializer>(
    items: &[Vec<u8>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    // Go's copy of an empty slice is nil, which it writes as `null`.
    serializer.collect_seq(
        items
            .iter()
            .map(|item| (!item.is_empty()).then(|| STANDARD.encode(item))),
    )
}

pub(super) fn read_bytes<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Vec<u8>>, D::Error> {
    let items: Vec<Option<String>> = or_default(deserializer)?;
    items
        .into_iter()
        .map(|item| {
            STANDARD
                .decode(item.unwrap_or_default())
                .map_err(de::Error::custom)
        })
        .collect()
}

/// Lays JSON out as `json.Marshal` followed by `json.Indent` with two spaces.
/// Text that was passed through unparsed loses its own layout and gets Go's
/// HTML-safe escapes.
pub(crate) fn indent(json: &str) -> String {
    let mut out = String::with_capacity(json.len() * 2);
    let mut depth = 0;
    let mut chars = json.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    let new_line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some(c) = chars.next() {
        if in_string {
            match c {
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                c => out.push(c),
            }
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
            continue;
        }
        match c {
            ' ' | '\t' | '\n' | '\r' => {}
            '{' | '[' => {
                out.push(c);
                while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
                let close = if c == '{' { '}' } else { ']' };
                if chars.next_if_eq(&close).is_some() {
                    out.push(close);
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                new_line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                new_line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            '"' => {
                in_string = true;
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}
