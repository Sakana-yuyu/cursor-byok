//! JSON encoded the way Go's `encoding/json` does it.
//!
//! Upstream prompt caches match request bytes, so the Rust version has to
//! produce the same text as the Go version for the same input.

use std::fmt::Write as _;

use serde_json::Value;

/// Compact JSON with sorted keys, HTML-safe escapes and Go's number format.
pub(crate) fn encode(value: &Value) -> String {
    let mut output = String::new();
    write_value(value, false, true, &mut output);
    output
}

/// Like [`encode`], but `<`, `>` and `&` stay as they are (Go's
/// `SetEscapeHTML(false)`).
pub(crate) fn encode_unescaped(value: &Value) -> String {
    let mut output = String::new();
    write_value(value, false, false, &mut output);
    output
}

/// Like [`encode`], but numbers keep their value and spelling, as Go does with
/// `json.Number`.
pub(crate) fn encode_exact(value: &Value) -> String {
    let mut output = String::new();
    write_value(value, true, true, &mut output);
    output
}

pub(crate) fn encode_str(text: &str) -> String {
    quote(text, true)
}

/// `text` as a JSON string; Go always escapes U+2028 and U+2029, and escapes
/// `<`, `>` and `&` unless told not to.
pub(crate) fn quote(text: &str, html: bool) -> String {
    let quoted = Value::from(text)
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    if html {
        quoted
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026")
    } else {
        quoted
    }
}

fn write_value(value: &Value, exact: bool, html: bool, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(flag) => output.push_str(if *flag { "true" } else { "false" }),
        // Go decodes every number into a float64 before encoding it again.
        Value::Number(number) if exact => output.push_str(&number.to_string()),
        Value::Number(number) => write_float(number.as_f64().unwrap_or_default(), output),
        Value::String(text) => output.push_str(&quote(text, html)),
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_value(item, exact, html, output);
            }
            output.push(']');
        }
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            output.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(&quote(key, html));
                output.push(':');
                write_value(&object[key], exact, html, output);
            }
            output.push('}');
        }
    }
}

fn write_float(number: f64, output: &mut String) {
    let magnitude = number.abs();
    if magnitude != 0.0 && !(1e-6..1e21).contains(&magnitude) {
        // Rust writes `1e-7` and `1e21`; Go signs positive exponents.
        let text = format!("{number:e}");
        match text.split_once('e') {
            Some((mantissa, exponent)) if !exponent.starts_with('-') => {
                let _ = write!(output, "{mantissa}e+{exponent}");
            }
            _ => output.push_str(&text),
        }
    } else {
        let _ = write!(output, "{number}");
    }
}
