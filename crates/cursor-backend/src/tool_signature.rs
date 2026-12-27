//! A short name for what a tool call does, so that a call repeated with the
//! same arguments can be told from one that changed them.
//!
//! The name is the tool and six bytes of a hash of the arguments' shape: the
//! keys and the kinds of values are kept, long text is hashed.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::shell_circuit::sprint_float;

/// Bytes of a hash kept in a signature.
const HASH_BYTES: usize = 6;

fn short_hash(text: &str) -> String {
    hex::encode(&Sha256::digest(text.as_bytes())[..HASH_BYTES])
}

/// The tool name in lower case with its words joined by `_`.
fn tool_name(name: &str) -> String {
    let name = name.to_lowercase();
    name.split_whitespace().collect::<Vec<_>>().join("_")
}

/// The signature of a call: the tool and the shape of its arguments.
/// Nothing for a call without a tool name.
pub fn signature(tool: &str, args_json: &str) -> String {
    let tool = tool_name(tool);
    if tool.is_empty() {
        return String::new();
    }
    format!("{tool}#{}", short_hash(&argument_shape(args_json)))
}

/// A signature that came from elsewhere, written the way `signature` does.
pub fn normalize_value(value: &str) -> String {
    let value = value.to_lowercase();
    if value.is_empty() {
        return String::new();
    }
    let (tool, hash) = match value.split_once('#') {
        Some((tool, hash)) => (tool_name(tool), Some(hash.trim())),
        None => (tool_name(&value), None),
    };
    match hash {
        Some(hash) if !tool.is_empty() && !hash.is_empty() => format!("{tool}#{hash}"),
        _ => tool,
    }
}

fn argument_shape(args_json: &str) -> String {
    if args_json.is_empty() {
        return "null".into();
    }
    let parsed = serde_json::from_str::<Value>(args_json)
        .or_else(|_| serde_json::from_str::<Value>(&repair_surrogates(args_json)));
    match parsed {
        Ok(value) => shape(&value),
        Err(_) => "invalid".into(),
    }
}

fn hex4(chars: &[char]) -> Option<u32> {
    if chars.len() < 4 {
        return None;
    }
    chars[..4]
        .iter()
        .try_fold(0u32, |acc, c| Some(acc * 16 + c.to_digit(16)?))
}

/// Go reads an escaped surrogate that has no partner as U+FFFD, where
/// `serde_json` refuses the text. Write such escapes as U+FFFD.
fn repair_surrogates(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        if chars[at] != '\\' {
            out.push(chars[at]);
            at += 1;
            continue;
        }
        if chars.get(at + 1) != Some(&'u') {
            out.extend(chars[at..(at + 2).min(chars.len())].iter());
            at += 2;
            continue;
        }
        let Some(unit) = hex4(&chars[at + 2..]) else {
            out.push(chars[at]);
            at += 1;
            continue;
        };
        let partner = (chars.get(at + 6) == Some(&'\\') && chars.get(at + 7) == Some(&'u'))
            .then(|| hex4(chars.get(at + 8..).unwrap_or(&[])))
            .flatten();
        match unit {
            0xD800..=0xDBFF if partner.is_some_and(|low| (0xDC00..=0xDFFF).contains(&low)) => {
                out.extend(chars[at..at + 12].iter());
                at += 12;
            }
            0xD800..=0xDFFF => {
                out.push_str("\\ufffd");
                at += 6;
            }
            _ => {
                out.extend(chars[at..at + 6].iter());
                at += 6;
            }
        }
    }
    out
}

fn shape(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => format!("bool:{flag}"),
        Value::Number(number) => format!("number:{}", sprint_float(number.as_f64().unwrap_or(0.0))),
        Value::String(text) => format!("string#{}", short_hash(text)),
        Value::Array(items) if items.is_empty() => "array[]".into(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(shape).collect();
            format!("array[{}]", parts.join(","))
        }
        Value::Object(map) if map.is_empty() => "object{}".into(),
        Value::Object(map) => {
            // Keys are trimmed and a key that is blank is dropped. The value
            // is then looked up by the trimmed key, so a key that had spaces
            // around it finds nothing unless the plain key is there too.
            let mut keys: Vec<&str> = map
                .keys()
                .map(|key| key.trim())
                .filter(|key| !key.is_empty())
                .collect();
            keys.sort_unstable();
            let parts: Vec<String> = keys
                .iter()
                .map(|key| format!("{key}:{}", map.get(*key).map_or("null".into(), shape)))
                .collect();
            format!("object{{{}}}", parts.join(","))
        }
    }
}
