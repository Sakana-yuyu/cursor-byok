//! Reading JSON into a struct the way Go's `encoding/json` does.
//!
//! The names match whatever their case, the last of a repeated name wins, a
//! `null` leaves a text as it was (and empties a list), and a value of the
//! wrong type is the first error reported while the rest is still read. A
//! syntax error reads nothing.

use std::collections::HashMap;
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::shell_circuit::lower;

/// What a field holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    TextList,
}

/// What was read.
#[derive(Debug, Default)]
pub(crate) struct Decoded {
    pub texts: HashMap<&'static str, String>,
    pub lists: HashMap<&'static str, Vec<String>>,
    /// The first thing that went wrong, worded as Go words it.
    pub error: Option<String>,
}

impl Decoded {
    pub fn text(&self, field: &str) -> String {
        self.texts.get(field).cloned().unwrap_or_default()
    }

    pub fn list(&self, field: &str) -> Vec<String> {
        self.lists.get(field).cloned().unwrap_or_default()
    }
}

/// The members of the object `raw`, in the order they were written,
/// duplicates kept. Nothing if it is not one.
pub(crate) fn members(raw: &str) -> Vec<(String, Box<RawValue>)> {
    serde_json::from_str::<Members>(raw)
        .map(|members| members.0)
        .unwrap_or_default()
}

struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> serde::Deserialize<'de> for Members {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Collect;
        impl<'de> Visitor<'de> for Collect {
            type Value = Members;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Members, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry::<String, Box<RawValue>>()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Collect)
    }
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Read `raw` into the fields of the struct `struct_name`. `prefix` goes in
/// front of every error. The detail of a syntax error is each parser's own.
pub(crate) fn decode_struct(
    raw: &str,
    prefix: &str,
    struct_name: &str,
    fields: &[(&'static str, Kind)],
) -> Decoded {
    let mut decoded = Decoded::default();
    let value = match serde_json::from_str::<Value>(raw) {
        Ok(value) => value,
        Err(error) => {
            let detail = if error.is_eof() {
                "unexpected end of JSON input".to_owned()
            } else {
                error.to_string()
            };
            decoded.error = Some(format!("{prefix}{detail}"));
            return decoded;
        }
    };
    match &value {
        Value::Null => return decoded,
        Value::Object(_) => {}
        other => {
            decoded.error = Some(format!(
                "{prefix}json: cannot unmarshal {} into Go value of type forwarder.{struct_name}",
                kind_of(other)
            ));
            return decoded;
        }
    }
    let mut mismatch = |field: &str, found: &str, wanted: &str| {
        decoded.error.get_or_insert_with(|| {
            format!(
                "{prefix}json: cannot unmarshal {found} into Go struct field {struct_name}.{field} of type {wanted}"
            )
        });
    };
    let mut texts: HashMap<&'static str, String> = HashMap::new();
    let mut lists: HashMap<&'static str, Vec<String>> = HashMap::new();
    for (name, raw_value) in members(raw) {
        let name = lower(&name);
        let Some(&(field, kind)) = fields.iter().find(|(field, _)| *field == name) else {
            continue;
        };
        let value: Value = serde_json::from_str(raw_value.get()).unwrap_or(Value::Null);
        match (kind, value) {
            (Kind::Text, Value::String(text)) => {
                texts.insert(field, text);
            }
            (Kind::Text, Value::Null) => {}
            (Kind::Text, other) => mismatch(field, kind_of(&other), "string"),
            (Kind::TextList, Value::Null) => {
                lists.insert(field, Vec::new());
            }
            (Kind::TextList, Value::Array(items)) => {
                // Elements are read into the slots a repeated list already
                // has, so one that is null or of the wrong type keeps its old
                // text.
                let old = lists.remove(field).unwrap_or_default();
                let items = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, item)| match item {
                        Value::String(text) => text,
                        other => {
                            if !other.is_null() {
                                mismatch(field, kind_of(&other), "string");
                            }
                            old.get(i).cloned().unwrap_or_default()
                        }
                    })
                    .collect();
                lists.insert(field, items);
            }
            (Kind::TextList, other) => mismatch(field, kind_of(&other), "[]string"),
        }
    }
    decoded.texts = texts;
    decoded.lists = lists;
    decoded
}
