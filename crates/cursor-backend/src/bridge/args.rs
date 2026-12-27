//! Reads the arguments a model gave a tool. Models are loose about types and
//! key names, so integers may arrive as strings and keys under aliases.

use serde_json::{Map, Value};

pub type Args = Map<String, Value>;

/// No arguments and `null` both mean none.
pub fn decode(raw: &str) -> Result<Args, String> {
    if raw.trim().is_empty() {
        return Ok(Args::new());
    }
    serde_json::from_str::<Option<Args>>(raw)
        .map(Option::unwrap_or_default)
        .map_err(|e| format!("invalid tool arguments JSON: {e}"))
}

/// The value of the first key that is present and not null.
fn value<'a, 'k>(args: &'a Args, keys: &[&'k str]) -> Option<(&'a Value, &'k str)> {
    keys.iter()
        .find_map(|&key| args.get(key).filter(|v| !v.is_null()).map(|v| (v, key)))
}

/// The first key holding a string; empty if none does.
pub fn string<'a>(args: &'a Args, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
}

/// The strings of the first array, trimmed and without the empty ones.
pub fn strings(args: &Args, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .find_map(|key| args.get(*key).and_then(Value::as_array))
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

pub fn boolean(args: &Args, key: &str) -> Result<Option<bool>, String> {
    match value(args, &[key]) {
        None => Ok(None),
        Some((value, key)) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("{key} must be a boolean")),
    }
}

fn whole(number: f64, key: &str, minimum: i64, maximum: i64) -> Result<i64, String> {
    if !number.is_finite() || number.trunc() != number {
        return Err(format!("{key} must be an integer"));
    }
    if number < minimum as f64 || number > maximum as f64 {
        return Err(format!("{key} is outside supported integer range"));
    }
    Ok(number as i64)
}

pub fn int32(args: &Args, keys: &[&str]) -> Result<Option<i32>, String> {
    let Some((value, key)) = value(args, keys) else {
        return Ok(None);
    };
    let parsed = signed(value, key, i64::from(i32::MIN), i64::from(i32::MAX))?;
    i32::try_from(parsed)
        .map(Some)
        .map_err(|_| format!("{key} is outside supported integer range"))
}

fn signed(value: &Value, key: &str, minimum: i64, maximum: i64) -> Result<i64, String> {
    let not_integer = || format!("{key} must be an integer");
    Ok(match value {
        Value::Number(number) => match number.as_i64() {
            Some(exact) => whole(exact as f64, key, minimum, maximum)?,
            None => whole(
                number.as_f64().ok_or_else(not_integer)?,
                key,
                minimum,
                maximum,
            )?,
        },
        Value::String(text) => {
            let text = text.trim();
            match text.parse::<i64>() {
                Ok(exact) => whole(exact as f64, key, minimum, maximum)?,
                Err(_) => whole(
                    text.parse().map_err(|_| not_integer())?,
                    key,
                    minimum,
                    maximum,
                )?,
            }
        }
        _ => return Err(not_integer()),
    })
}

pub fn int64(args: &Args, keys: &[&str]) -> Result<Option<i64>, String> {
    let Some((value, key)) = value(args, keys) else {
        return Ok(None);
    };
    signed(value, key, i64::MIN, i64::MAX).map(Some)
}

pub fn float(args: &Args, keys: &[&str]) -> Result<Option<f64>, String> {
    let Some((value, key)) = value(args, keys) else {
        return Ok(None);
    };
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok().filter(|n: &f64| n.is_finite()),
        _ => None,
    }
    .map(Some)
    .ok_or_else(|| format!("{key} must be a finite number"))
}

/// Unlike [`int32`], only plain digits are accepted.
pub fn uint32(args: &Args, keys: &[&str]) -> Result<Option<u32>, String> {
    let Some((value, key)) = value(args, keys) else {
        return Ok(None);
    };
    let invalid = || format!("{key} must be a non-negative integer");
    let outside = || format!("{key} is outside supported unsigned integer range");
    match value {
        // A number written as `1.0` or `1e3` is not accepted here.
        Value::Number(number) => {
            let number = number.as_u64().ok_or_else(invalid)?;
            u32::try_from(number).map(Some).map_err(|_| outside())
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            let number: u64 = text.parse().map_err(|_| invalid())?;
            u32::try_from(number).map(Some).map_err(|_| outside())
        }
        _ => Err(invalid()),
    }
}
