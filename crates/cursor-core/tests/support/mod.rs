//! Argument decoding and replay for the golden cases recorded from the Go original.

use std::panic::{AssertUnwindSafe, catch_unwind};

use base64::Engine;

pub use serde_json::Value;
use serde_json::json;

/// Argument `i`, decoded from JSON into the function's parameter type.
///
/// Recorded arguments follow Go's rules: `null` is the zero value, and a `[]byte`
/// appears as an array of numbers where the Rust side takes base64 text.
pub fn arg<T: serde::de::DeserializeOwned>(args: &[Value], i: usize) -> Result<T, String> {
    let value = args.get(i).cloned().unwrap_or(Value::Null);
    let first = match serde_json::from_value(value.clone()) {
        Ok(out) => return Ok(out),
        Err(e) => format!("argument {i}: {e}"),
    };
    let fallbacks = match &value {
        Value::Null => vec![json!(""), json!(0), json!(false), json!([]), json!({})],
        Value::Array(items) => {
            let bytes: Option<Vec<u8>> = items
                .iter()
                .map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect();
            bytes
                .map(|b| vec![json!(base64::engine::general_purpose::STANDARD.encode(b))])
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    fallbacks
        .into_iter()
        .find_map(|v| serde_json::from_value(v).ok())
        .ok_or(first)
}

/// A float argument: JSON has no NaN or infinities, so they arrive as `{"$num": "NaN"}`.
pub fn num(args: &[Value], i: usize) -> Result<f64, String> {
    match args.get(i) {
        Some(Value::Object(o)) => match o.get("$num").and_then(Value::as_str) {
            Some("NaN") => Ok(f64::NAN),
            Some("Infinity") => Ok(f64::INFINITY),
            Some("-Infinity") => Ok(f64::NEG_INFINITY),
            Some("-0") => Ok(-0.0),
            _ => Err(format!("argument {i}: not a number")),
        },
        _ => arg(args, i),
    }
}

pub fn num_vec(args: &[Value], i: usize) -> Result<Vec<f64>, String> {
    match args.get(i) {
        Some(Value::Array(items)) => (0..items.len()).map(|j| num(items, j)).collect(),
        _ => arg(args, i),
    }
}

pub fn opt_num_vec(args: &[Value], i: usize) -> Result<Option<Vec<f64>>, String> {
    match args.get(i) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => num_vec(args, i).map(Some),
    }
}

pub fn opt_num(args: &[Value], i: usize) -> Result<Option<f64>, String> {
    match args.get(i) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => num(args, i).map(Some),
    }
}

pub fn out_num(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }})
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

/// Runs every recorded case of `module` through `dispatch` and reports mismatches.
pub fn replay(module: &str, dispatch: fn(&str, &[Value]) -> Result<Value, String>) {
    let path = format!("{}/tests/golden/{module}.jsonl", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect(&path);
    enter_scratch_dir();
    let (mut total, mut failed) = (0, Vec::new());
    for (line, raw) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        total += 1;
        let case: Value = serde_json::from_str(raw).expect("golden case is JSON");
        let name = case["fn"].as_str().expect("case names a function");
        let args = case["args"].as_array().cloned().unwrap_or_default();
        let got = catch_unwind(AssertUnwindSafe(|| dispatch(name, &args)));
        let matches = match (&got, case.get("ok"), case.get("error")) {
            (Ok(Ok(v)), Some(want), _) => normalize(v) == normalize(want),
            (Ok(Err(e)), _, Some(want)) => want.as_str() == Some(e),
            // Go panics and Rust panics word their messages differently.
            (Err(_), None, None) => case.get("panic").is_some(),
            _ => false,
        };
        if !matches {
            let got = match got {
                Ok(r) => format!("{r:?}"),
                Err(_) => "panic".into(),
            };
            failed.push(format!(
                "line {}: {}\n    got {}",
                line + 1,
                clip(raw),
                clip(&got)
            ));
        }
    }
    assert!(
        failed.is_empty(),
        "{module}: {}/{total} cases differ\n{}",
        failed.len(),
        failed
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!("{module}: {total} cases match");
}

/// Some recorded cases use relative file paths; keep their effects out of the tree.
fn enter_scratch_dir() {
    static DIR: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("cursor-core-golden-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        std::env::set_current_dir(&dir).expect("enter scratch dir");
    });
}

/// Go's `omitempty` drops zero-valued fields and treats nil and empty slices alike.
fn normalize(v: &Value) -> Value {
    match v {
        Value::Array(a) if a.is_empty() => Value::Null,
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), normalize(v)))
                .filter(|(_, v)| !is_zero(v))
                .collect(),
        ),
        // Go prints an integral float as `3`, serde_json as `3.0`.
        Value::Number(n) if n.is_f64() => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9e15 => json!(f as i64),
            _ => v.clone(),
        },
        other => other.clone(),
    }
}

fn is_zero(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Array(_) => false,
    }
}

fn clip(s: &str) -> String {
    s.chars().take(400).collect()
}
