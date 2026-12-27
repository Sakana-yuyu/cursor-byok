//! The rules for the Shell an inspect (read-only) subagent may use.
//!
//! The server holds this line before a call is dispatched; the prompt only
//! describes it. A call is either turned down with a message, or let through,
//! possibly with its arguments rewritten so that it cannot do more than it
//! looks like.

use std::collections::BTreeMap;

use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::model::go_json;
use crate::shell_circuit::lower;

/// The longest the command may be waited for, in milliseconds.
const MAX_BLOCK_UNTIL_MS: i64 = 120_000;

/// Git subcommands that only read. `config`, `worktree`, `ls-remote` and
/// `fetch` are left out on purpose.
const GIT_READONLY: [&str; 19] = [
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "rev-parse",
    "merge-base",
    "tag",
    "branch",
    "remote",
    "ls-tree",
    "ls-files",
    "grep",
    "describe",
    "shortlog",
    "cherry",
    "count-objects",
    "stash",
    "reflog",
];

/// Subcommands whose arguments would create or delete refs, so only flags
/// that list are let through.
const GIT_LIST_ONLY: [&str; 3] = ["tag", "branch", "remote"];

/// Other programs that only look, with the argument one of them must start
/// with (`certutil` only to hash a file).
const SIMPLE: [(&str, &str); 10] = [
    ("tasklist", ""),
    ("netstat", ""),
    ("ps", ""),
    ("ss", ""),
    ("lsof", ""),
    ("sha256sum", ""),
    ("sha1sum", ""),
    ("md5sum", ""),
    ("shasum", ""),
    ("certutil", "-hashfile"),
];

/// Go's `%q`, for the text that can end up in a message.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Check the arguments of an inspect subagent's Shell call. Gives back the
/// arguments to run with, or the reason the call is turned down.
pub fn apply(args_json: &str, workspace_paths: &[String]) -> Result<String, String> {
    let mut args = decode_args(args_json)?;
    let mut mutated = false;
    // Asking for a looser sandbox is not something this subagent may do.
    mutated |= args.remove("required_permissions").is_some();
    // Only background commands care, and this one is not allowed to be one.
    for key in ["notify_on_output", "notifyOnOutput"] {
        mutated |= args.remove(key).is_some();
    }
    // A profile can wrap the command in a launcher the checks never see.
    let profile = read_string(&args, &["profile"]);
    if !profile.trim().is_empty() && profile.trim() != "auto" {
        args.insert("profile".into(), Value::from("auto"));
        mutated = true;
    }
    match read_int64(&args, &["block_until_ms", "blockUntilMS"]) {
        Err(()) => return Err("inspect Shell block_until_ms must be an integer".into()),
        Ok(Some(wait)) if wait <= 0 || wait > MAX_BLOCK_UNTIL_MS => {
            return Err(format!(
                "inspect Shell block_until_ms must stay within a short foreground window (1-{MAX_BLOCK_UNTIL_MS} ms)"
            ));
        }
        Ok(_) => {}
    }
    validate_working_directory(
        &read_string(&args, &["working_directory", "workingDirectory"]),
        workspace_paths,
    )?;
    let tokens = match parse_command(&read_string(&args, &["command"])) {
        Some(tokens) if !tokens.is_empty() => tokens,
        _ => {
            return Err("inspect Shell only accepts a single simple command without pipes, redirection, variables, or command substitution".into());
        }
    };
    if let Some(rewritten) = validate_tokens(&tokens)? {
        args.insert("command".into(), Value::from(join_tokens(&rewritten)));
        mutated = true;
    }
    if !mutated {
        return Ok(args_json.to_owned());
    }
    Ok(encode_args(args_json, &args))
}

/// The arguments as Go writes them back: sorted keys, numbers as they were
/// spelled. `args` is what was read, with the changes made to it.
fn encode_args(original: &str, args: &Map<String, Value>) -> String {
    let raw: BTreeMap<String, Box<RawValue>> = serde_json::from_str(original).unwrap_or_default();
    let members: Vec<String> = args
        .keys()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|key| {
            let value = match (args.get(key), raw.get(key)) {
                // Untouched members keep what the model wrote.
                (Some(now), Some(then))
                    if serde_json::from_str::<Value>(then.get()).ok().as_ref() == Some(now) =>
                {
                    reencode(then.get())
                }
                (Some(now), _) => go_json::encode_exact(now),
                (None, _) => String::new(),
            };
            format!("{}:{value}", go_json::encode_str(key))
        })
        .collect();
    format!("{{{}}}", members.join(","))
}

/// A JSON text written compactly, keys sorted, numbers left as spelled.
fn reencode(text: &str) -> String {
    let text = text.trim();
    match text.as_bytes().first() {
        Some(b'{') => {
            let members: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(text).unwrap_or_default();
            let parts: Vec<String> = members
                .iter()
                .map(|(key, value)| {
                    format!("{}:{}", go_json::encode_str(key), reencode(value.get()))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Some(b'[') => {
            let items: Vec<Box<RawValue>> = serde_json::from_str(text).unwrap_or_default();
            let parts: Vec<String> = items.iter().map(|item| reencode(item.get())).collect();
            format!("[{}]", parts.join(","))
        }
        Some(b'"') => serde_json::from_str::<String>(text)
            .map(|string| go_json::encode_str(&string))
            .unwrap_or_else(|_| text.to_owned()),
        _ => text.to_owned(),
    }
}

/// The arguments as a map, with the messages Go's `DecodeArgsMap` gives; the
/// detail of a syntax error is each parser's own.
pub(crate) fn decode_args_map(raw: &str) -> Result<Map<String, Value>, String> {
    const INVALID: &str = "invalid tool arguments JSON: ";
    let mut values = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    let first = match values.next() {
        Some(Ok(value)) => value,
        Some(Err(error)) if error.is_eof() => return Err(format!("{INVALID}unexpected EOF")),
        Some(Err(error)) => return Err(format!("{INVALID}{error}")),
        None => return Ok(Map::new()),
    };
    let map = match first {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        other => {
            let kind = match other {
                Value::Array(_) => "array",
                Value::String(_) => "string",
                Value::Bool(_) => "bool",
                _ => "number",
            };
            return Err(format!(
                "{INVALID}json: cannot unmarshal {kind} into Go value of type map[string]interface {{}}"
            ));
        }
    };
    match values.next() {
        None => Ok(map),
        Some(Ok(_)) => Err("invalid JSON arguments: multiple top-level values".into()),
        Some(Err(error)) => Err(error.to_string()),
    }
}

fn decode_args(raw: &str) -> Result<Map<String, Value>, String> {
    decode_args_map(raw).map_err(|message| format!("decode Shell args: {message}"))
}

/// The first of the keys that holds a string.
pub(crate) fn read_string(args: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| match args.get(*key) {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        })
        .next()
        .unwrap_or_default()
}

/// The first of the keys that is set (not null) read as an integer, with
/// the messages of Go's `ReadInt64Arg`. A number, or a string that holds
/// one, will do; so will a fraction that is whole.
pub(crate) fn read_int64_arg(
    args: &Map<String, Value>,
    keys: &[&str],
) -> Result<Option<i64>, String> {
    let Some((key, value)) = keys
        .iter()
        .filter_map(|key| args.get(*key).map(|value| (*key, value)))
        .find(|(_, value)| !value.is_null())
    else {
        return Ok(None);
    };
    let not_integer = || format!("{key} must be an integer");
    let from_float = |float: f64| -> Result<i64, String> {
        if !float.is_finite() || float.trunc() != float {
            return Err(not_integer());
        }
        if !(-9_223_372_036_854_775_808.0..=9_223_372_036_854_775_808.0).contains(&float) {
            return Err(format!("{key} is outside supported integer range"));
        }
        // 2^63 does not fit; Go's conversion lands on the smallest value.
        Ok(if float == 9_223_372_036_854_775_808.0 {
            i64::MIN
        } else {
            float as i64
        })
    };
    match value {
        Value::Number(number) => match number.as_i64() {
            Some(whole) => Ok(Some(whole)),
            None => from_float(number.as_f64().ok_or_else(not_integer)?).map(Some),
        },
        Value::String(text) => {
            let text = text.trim();
            match text.parse::<i64>() {
                Ok(whole) => Ok(Some(whole)),
                Err(_) => from_float(text.parse::<f64>().map_err(|_| not_integer())?).map(Some),
            }
        }
        _ => Err(not_integer()),
    }
}

/// Like [`read_int64_arg`], for a caller that only needs to know it failed.
fn read_int64(args: &Map<String, Value>, keys: &[&str]) -> Result<Option<i64>, ()> {
    read_int64_arg(args, keys).map_err(|_| ())
}

/// Split a command the way the allow-list reads it: quotes are honoured,
/// and outside them pipes, redirection, variables and substitution are not
/// accepted. `None` when the command is not a single simple one.
fn parse_command(command: &str) -> Option<Vec<String>> {
    let bytes = command.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut tokens: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut in_token = false;
    let mut at = 0;
    while at < bytes.len() {
        let ch = bytes[at];
        match ch {
            b'"' | b'\'' => {
                in_token = true;
                let mut closed = false;
                at += 1;
                while at < bytes.len() {
                    let c = bytes[at];
                    if ch == b'"' && c == b'\\' && bytes.get(at + 1) == Some(&b'"') {
                        current.push(b'"');
                        at += 2;
                        continue;
                    }
                    if c == ch {
                        closed = true;
                        break;
                    }
                    current.push(c);
                    at += 1;
                }
                if !closed {
                    return None;
                }
            }
            b' ' | b'\t' => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            b'$' | b';' | b'|' | b'&' | b'`' | b'<' | b'>' | b'(' | b')' | b'{' | b'}' | b'['
            | b']' | b'^' | b'\r' | b'\n' => return None,
            _ => {
                current.push(ch);
                in_token = true;
            }
        }
        at += 1;
    }
    if in_token {
        tokens.push(current);
    }
    // Only ASCII bytes were used to cut the text, so each piece is text.
    let tokens: Vec<String> = tokens
        .into_iter()
        .map(|token| String::from_utf8_lossy(&token).into_owned())
        .collect();
    if tokens.is_empty() || tokens[0].contains('=') {
        return None;
    }
    Some(tokens)
}

/// Put a command line back together, quoting what has blanks in it.
fn join_tokens(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| {
            if token.contains([' ', '\t']) {
                format!("\"{}\"", token.replace('"', "\\\""))
            } else {
                token.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_path(path: &str) -> String {
    lower(&path.trim().replace('\\', "/"))
        .trim_end_matches('/')
        .to_owned()
}

/// Keep the command inside the session's workspace.
fn validate_working_directory(directory: &str, workspaces: &[String]) -> Result<(), String> {
    let trimmed = directory.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let normalized = normalize_path(trimmed);
    for workspace in workspaces {
        let workspace = normalize_path(workspace);
        if workspace.is_empty() {
            continue;
        }
        if normalized == workspace || normalized.starts_with(&format!("{workspace}/")) {
            return Ok(());
        }
    }
    Err(format!(
        "inspect Shell working_directory must stay inside the workspace: {trimmed}"
    ))
}

/// Check the program and its arguments. `Some` is the command to run in
/// place of the one given.
fn validate_tokens(tokens: &[String]) -> Result<Option<Vec<String>>, String> {
    if tokens[0].contains(['/', '\\']) {
        return Err(format!(
            "inspect Shell requires a bare executable name: {}",
            tokens[0]
        ));
    }
    let lowered = lower(&tokens[0]);
    let executable = lowered.strip_suffix(".exe").unwrap_or(&lowered);
    if executable == "git" {
        return validate_git(tokens).map(Some);
    }
    let Some((_, required)) = SIMPLE.iter().find(|(name, _)| *name == executable) else {
        return Err(format!(
            "inspect Shell command {} is not in the read-only whitelist",
            quoted(&tokens[0])
        ));
    };
    if !required.is_empty() && (tokens.len() < 2 || lower(&tokens[1]) != lower(required)) {
        return Err(format!(
            "inspect Shell {} is only allowed as {}",
            quoted(executable),
            quoted(&format!("{executable} {required}"))
        ));
    }
    Ok(None)
}

fn validate_git(tokens: &[String]) -> Result<Vec<String>, String> {
    let mut at = 1;
    while at < tokens.len() {
        let flag = lower(&tokens[at]);
        if flag != "--no-pager" && flag != "--no-optional-locks" {
            break;
        }
        at += 1;
    }
    if at >= tokens.len() {
        return Err("inspect Shell git requires a read-only subcommand".into());
    }
    let subcommand = lower(&tokens[at]);
    if !GIT_READONLY.contains(&subcommand.as_str()) {
        return Err(format!(
            "inspect Shell git subcommand {} is not read-only",
            quoted(&tokens[at])
        ));
    }
    let rest = &tokens[at + 1..];
    if GIT_LIST_ONLY.contains(&subcommand.as_str()) {
        for token in rest {
            if !token.starts_with('-') {
                return Err(format!(
                    "inspect Shell git {subcommand} only allows list-style flags, positional arguments would mutate refs"
                ));
            }
            if !is_list_flag(token) {
                return Err(format!(
                    "inspect Shell git {subcommand} flag {} is not allowed",
                    quoted(token)
                ));
            }
        }
    } else {
        match subcommand.as_str() {
            "stash" if rest.is_empty() || lower(&rest[0]) != "list" => {
                return Err(r#"inspect Shell git stash only allows "git stash list""#.into());
            }
            "reflog"
                if !rest.is_empty() && !rest[0].starts_with('-') && lower(&rest[0]) != "show" =>
            {
                return Err(
                    r#"inspect Shell git reflog only allows "git reflog" or "git reflog show""#
                        .into(),
                );
            }
            _ => {}
        }
        for token in rest {
            let lowered = lower(token);
            if lowered == "--output" || lowered.starts_with("--output=") || lowered == "--ext-diff"
            {
                return Err(format!(
                    "inspect Shell git flag {} is not allowed",
                    quoted(token)
                ));
            }
            // -O and --open-files-in-pager start a pager: any command.
            if subcommand == "grep"
                && (token.starts_with("-O") || lowered.starts_with("--open-files-in-pager"))
            {
                return Err(format!(
                    "inspect Shell git grep flag {} is not allowed",
                    quoted(token)
                ));
            }
        }
    }
    // No pager to wait on, and no index lock to take.
    let mut command = vec![
        tokens[0].clone(),
        "--no-pager".into(),
        "--no-optional-locks".into(),
        tokens[at].clone(),
    ];
    command.extend(rest.iter().cloned());
    Ok(command)
}

fn is_list_flag(token: &str) -> bool {
    let lowered = lower(token);
    matches!(
        lowered.as_str(),
        "-a" | "-v"
            | "-vv"
            | "-l"
            | "--all"
            | "--list"
            | "--verbose"
            | "--show-current"
            | "--merged"
            | "--no-merged"
    ) || [
        "--sort=",
        "--format=",
        "--points-at=",
        "--contains=",
        "--column",
    ]
    .iter()
    .any(|prefix| lowered.starts_with(prefix))
}
