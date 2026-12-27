//! The read-only query tools (Read, Ls, Glob, Grep, ReadLints) a delegated
//! worker runs inside this process, kept to the workspace.
//!
//! The model behind a worker is an outside one, so every path it names is
//! held to the workspace here: `..`, an absolute path elsewhere, or a link
//! that leads out are all turned down.

use std::path::Path;

use regex::Regex;
use serde_json::{Map, Value};

use crate::go_path;
use crate::readonly_shell::{decode_args_map, read_string};
use crate::terminal_file::lossy_per_byte;

const READ_MAX_BYTES: usize = 64 * 1024;
const GREP_MAX_BYTES: u64 = 512 * 1024;
const GREP_MAX_MATCHES: usize = 200;
const GREP_MAX_OUTPUT: usize = 32 * 1024;
const GREP_MAX_VISITED: usize = 20000;

/// What runs a query tool: `cancelled` gives the error text of the call's
/// context once it has ended.
pub fn execute(
    tool_name: &str,
    args_json: &str,
    workspace_hint: &str,
    cancelled: &dyn Fn() -> Option<String>,
) -> Result<String, String> {
    if let Some(message) = cancelled() {
        return Err(message);
    }
    let tool = tool_name.trim();
    let args =
        decode_args_map(args_json).map_err(|message| format!("decode {tool} args: {message}"))?;
    let workspace = match workspace_hint.trim() {
        "" => ".",
        trimmed => trimmed,
    };
    let read_arg = |names: &[&str]| -> String {
        for name in names {
            let value = read_string(&args, &[name]);
            if !value.trim().is_empty() {
                return value.trim().to_string();
            }
        }
        String::new()
    };
    match tool {
        "Read" => {
            let target = constrain_workspace_path(
                workspace,
                &read_arg(&["path", "Path", "file_path", "filePath", "file"]),
            )?;
            if Path::new(&target).is_dir() {
                return Err(format!("read {target}: Incorrect function."));
            }
            let mut content = std::fs::read(&target).map_err(|e| io_error("open", &target, &e))?;
            let truncated = content.len() > READ_MAX_BYTES;
            content.truncate(READ_MAX_BYTES);
            let mut result = format!("文件内容（{target}）：\n{}", lossy_per_byte(&content));
            if truncated {
                result.push_str("\n...[truncated]");
            }
            Ok(result)
        }
        "Ls" => {
            let target = constrain_workspace_path(
                workspace,
                &read_arg(&["path", "Path", "dir", "directory"]),
            )?;
            let mut names = read_dir_names(&target)?;
            names.sort();
            let lines: Vec<String> = names
                .into_iter()
                .map(|(name, is_dir)| if is_dir { format!("{name}/") } else { name })
                .collect();
            if lines.is_empty() {
                return Ok("（目录为空）".to_string());
            }
            Ok(lines.join("\n"))
        }
        "Glob" => {
            let pattern = read_arg(&["pattern", "glob", "Path", "path"]);
            if pattern.is_empty() {
                return Err("glob pattern is required".to_string());
            }
            let pattern = constrain_glob_pattern(workspace, &pattern)?;
            let matches =
                go_path::glob(&pattern).map_err(|_| "syntax error in pattern".to_string())?;
            let matches = constrain_glob_matches(workspace, matches);
            if matches.is_empty() {
                return Ok("（无匹配）".to_string());
            }
            Ok(matches.join("\n"))
        }
        "Grep" => grep(&args, workspace, &read_arg, cancelled),
        "ReadLints" => Ok("（本地委派 worker 不提供 lint 诊断数据）".to_string()),
        other => Err(format!("unsupported local query tool {other:?}")),
    }
}

/// Go's wording of a failed file call: `open <path>: <what Windows says>`.
fn io_error(op: &str, path: &str, error: &std::io::Error) -> String {
    // Go asks Windows for the English text, whatever the language of the machine.
    let english = match error.raw_os_error() {
        Some(2) => Some("The system cannot find the file specified."),
        Some(3) => Some("The system cannot find the path specified."),
        Some(5) => Some("Access is denied."),
        Some(32) => {
            Some("The process cannot access the file because it is being used by another process.")
        }
        Some(123) => Some("The filename, directory name, or volume label syntax is incorrect."),
        Some(267) => Some("The system cannot find the path specified."),
        _ => None,
    };
    let text = error.to_string();
    let text = english.unwrap_or_else(|| text.split(" (os error").next().unwrap_or(&text));
    format!("{op} {path}: {text}")
}

fn read_dir_names(target: &str) -> Result<Vec<(String, bool)>, String> {
    // Go opens the folder first, so a missing one reads as a missing file.
    match std::fs::metadata(target) {
        Err(e) => return Err(io_error("open", target, &e)),
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "open {target}: The system cannot find the path specified."
            ));
        }
        Ok(_) => {}
    }
    let entries = std::fs::read_dir(target).map_err(|e| io_error("open", target, &e))?;
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        out.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
    }
    Ok(out)
}

/// The real path of the workspace: the folder itself may be a link.
pub fn resolve_workspace_base(workspace: &str) -> String {
    let Some(base) = go_path::abs(workspace) else {
        return workspace.to_string();
    };
    go_path::eval_symlinks(&base).unwrap_or(base)
}

fn ensure_inside(base: &str, resolved: &str) -> Result<(), String> {
    let Ok(rel) = go_path::rel(base, resolved) else {
        return Err(format!("path outside workspace: {resolved}"));
    };
    if rel == ".." || rel.starts_with("..\\") {
        return Err(format!("path escapes workspace: {resolved}"));
    }
    Ok(())
}

/// A path put inside the workspace, or the error why it cannot be.
pub fn constrain_workspace_path(workspace: &str, value: &str) -> Result<String, String> {
    let mut value = value.trim().to_string();
    if value.is_empty() {
        value = ".".to_string();
    }
    let base = resolve_workspace_base(workspace);
    if !go_path::is_abs(&value) {
        value = go_path::join(&[&base, &value]);
    }
    let mut resolved = go_path::clean(&value);
    ensure_inside(&base, &resolved)?;
    if let Some(evaluated) = go_path::eval_symlinks(&resolved) {
        ensure_inside(&base, &evaluated)?;
        resolved = evaluated;
    }
    Ok(resolved)
}

/// A glob pattern made absolute and cleaned, once the fixed part in front of
/// the first wildcard is known to lie inside the workspace.
pub fn constrain_glob_pattern(workspace: &str, pattern: &str) -> Result<String, String> {
    let mut pattern = pattern.trim().to_string();
    if pattern.is_empty() {
        return Err("glob pattern is required".to_string());
    }
    let base = resolve_workspace_base(workspace);
    if !go_path::is_abs(&pattern) {
        pattern = go_path::join(&[&base, &pattern]);
    }
    let cleaned = go_path::clean(&pattern);
    let mut fixed = cleaned.as_str();
    if let Some(index) = fixed.find(['*', '?', '[']) {
        fixed = &fixed[..index];
    }
    let fixed = if fixed.is_empty() { "." } else { fixed };
    constrain_workspace_path(&base, fixed)?;
    Ok(cleaned)
}

/// The matches whose real path is still inside the workspace.
pub fn constrain_glob_matches(workspace: &str, matches: Vec<String>) -> Vec<String> {
    if matches.is_empty() {
        return matches;
    }
    let base = resolve_workspace_base(workspace);
    matches
        .into_iter()
        .filter(|candidate| {
            let mut resolved = go_path::clean(candidate);
            if let Some(evaluated) = go_path::eval_symlinks(&resolved) {
                resolved = evaluated;
            }
            ensure_inside(&base, &resolved).is_ok()
        })
        .collect()
}

fn skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "dist"
            | "build"
            | "logs"
            | "runtime"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".reasonix"
            | ".superpowers"
    )
}

/// Go's `regexp.QuoteMeta` for one character.
fn quote_meta(out: &mut String, c: char) {
    if "\\.+*?()|[]{}^$".contains(c) {
        out.push('\\');
    }
    out.push(c);
}

/// The regular expression for an include glob. Go turns each byte of the
/// text into a character of that value, so a non-ASCII name never matches.
pub fn glob_to_regex(pattern: &str) -> String {
    let mut out = String::from("(?i)^");
    let parts: Vec<&str> = pattern.split('/').collect();
    let mut skip_sep = false;
    for (index, part) in parts.iter().enumerate() {
        if *part == "**" {
            if index > 0 {
                out.push('/');
            }
            if index < parts.len() - 1 {
                out.push_str("(?:.*/)?");
                skip_sep = true;
            } else {
                out.push_str(".*");
            }
            continue;
        }
        if index > 0 && !skip_sep {
            out.push('/');
        }
        skip_sep = false;
        for byte in part.bytes() {
            match byte {
                b'*' => out.push_str("[^/]*"),
                b'?' => out.push_str("[^/]"),
                other => quote_meta(&mut out, char::from(other)),
            }
        }
    }
    out.push('$');
    out
}

/// Go's regexp reads `\w \d \s \b` as ASCII only; this crate's are Unicode.
/// The pattern is rewritten so that they mean what Go means.
fn go_flavoured(pattern: &str) -> String {
    let mut out = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '{' {
            // Go reads a brace that is not `{n}`, `{n,}` or `{n,m}` as text.
            let rest = chars.as_str();
            let close = rest.find('}');
            let is_repeat = close.is_some_and(|end| {
                let body = &rest[..end];
                let mut parts = body.splitn(2, ',');
                let low = parts.next().unwrap_or("");
                let high = parts.next();
                !low.is_empty()
                    && low.bytes().all(|b| b.is_ascii_digit())
                    && high.is_none_or(|h| h.bytes().all(|b| b.is_ascii_digit()))
            });
            if !is_repeat {
                out.push('\\');
            }
            out.push('{');
            continue;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('w') => out.push_str("[0-9A-Za-z_]"),
            Some('W') => out.push_str("[^0-9A-Za-z_]"),
            Some('d') => out.push_str("[0-9]"),
            Some('D') => out.push_str("[^0-9]"),
            Some('s') => out.push_str("[\\t\\n\\f\\r ]"),
            Some('S') => out.push_str("[^\\t\\n\\f\\r ]"),
            Some('Q') => {
                // Go reads what follows as plain text up to `\E`.
                let rest = chars.as_str();
                let (literal, after) = match rest.find("\\E") {
                    Some(end) => (&rest[..end], &rest[end + 2..]),
                    None => (rest, ""),
                };
                out.push_str(&regex::escape(literal));
                chars = after.chars();
            }
            Some('b') => out.push_str("(?-u:\\b)"),
            Some('B') => out.push_str("(?-u:\\B)"),
            Some(other) => {
                out.push('\\');
                out.push(other);
                // `\p{Greek}` and `\x{e9}` carry their own braces.
                if matches!(other, 'p' | 'P' | 'x') && chars.as_str().starts_with('{') {
                    let rest = chars.as_str();
                    if let Some(end) = rest.find('}') {
                        out.push_str(&rest[..=end]);
                        chars = rest[end + 1..].chars();
                    }
                }
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Go turns down a repeat count above 1000; this crate allows far more.
fn has_oversized_repeat(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' {
            let close = pattern[i..].find('}').map(|n| i + n);
            if let Some(close) = close {
                let body = &pattern[i + 1..close];
                let mut numbers = body.splitn(2, ',');
                let low = numbers.next().unwrap_or("");
                let high = numbers.next();
                let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
                if digits(low) && high.is_none_or(|h| h.is_empty() || digits(h)) {
                    let big = |t: &str| t.parse::<u64>().map_or(!t.is_empty(), |n| n > 1000);
                    if big(low) || high.is_some_and(|h| !h.is_empty() && big(h)) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn compile(pattern: &str) -> Result<Regex, String> {
    if has_oversized_repeat(pattern) {
        return Err("invalid repeat count".to_string());
    }
    Regex::new(&go_flavoured(pattern)).map_err(|e| e.to_string())
}

fn grep(
    args: &Map<String, Value>,
    workspace: &str,
    read_arg: &dyn Fn(&[&str]) -> String,
    cancelled: &dyn Fn() -> Option<String>,
) -> Result<String, String> {
    let pattern = read_arg(&["pattern", "regex", "regexp"]);
    if pattern.is_empty() {
        return Err("grep pattern is required".to_string());
    }
    let re = compile(&pattern).map_err(|e| format!("invalid grep pattern: {e}"))?;
    let _ = args;
    let output_mode = read_arg(&["output_mode", "outputMode", "mode"]).to_lowercase();
    let include_glob = read_arg(&["glob", "include"]);
    let include = if !include_glob.is_empty() && include_glob != "*" {
        Some(
            compile(&glob_to_regex(&include_glob))
                .map_err(|e| format!("invalid grep glob: {e}"))?,
        )
    } else {
        None
    };
    let mut target = read_arg(&["path", "Path"]);
    if target.is_empty() {
        target = workspace.to_string();
    }
    let target = constrain_workspace_path(workspace, &target)?;
    let meta = std::fs::metadata(&target).map_err(|e| {
        // Go's `Stat` names the call that failed: an invalid name only
        // fails the second, `CreateFile`.
        let call = if e.raw_os_error() == Some(123) {
            "CreateFile"
        } else {
            "GetFileAttributesEx"
        };
        io_error(call, &target, &e)
    })?;
    if !meta.is_dir() {
        return Ok(grep_file(&target, &target, &re, &output_mode));
    }
    let mut walk = Walk {
        root: &target,
        re: &re,
        include: include.as_ref(),
        output_mode: &output_mode,
        cancelled,
        out: String::new(),
        match_count: 0,
        visited: 0,
    };
    walk.dir(&target)?;
    if walk.out.is_empty() {
        return Ok("（无匹配）".to_string());
    }
    Ok(truncate_output(&walk.out))
}

struct Walk<'a> {
    root: &'a str,
    re: &'a Regex,
    include: Option<&'a Regex>,
    output_mode: &'a str,
    cancelled: &'a dyn Fn() -> Option<String>,
    out: String,
    match_count: usize,
    visited: usize,
}

impl Walk<'_> {
    fn dir(&mut self, dir: &str) -> Result<(), String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        let mut items: Vec<(String, std::fs::FileType)> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                Some((
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.file_type().ok()?,
                ))
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, kind) in items {
            let path = go_path::join(&[dir, &name]);
            if let Some(message) = (self.cancelled)() {
                return Err(message);
            }
            if kind.is_dir() {
                if !skip_dir(&name) {
                    self.dir(&path)?;
                }
                continue;
            }
            if kind.is_symlink() {
                continue;
            }
            if let Some(include) = self.include {
                match go_path::rel(self.root, &path) {
                    Ok(rel) if include.is_match(&rel.replace('\\', "/")) => {}
                    _ => continue,
                }
            }
            if self.match_count >= GREP_MAX_MATCHES {
                continue;
            }
            self.visited += 1;
            if self.visited > GREP_MAX_VISITED {
                return Err(format!(
                    "grep visited file limit reached ({GREP_MAX_VISITED})"
                ));
            }
            let lines = grep_file(&path, self.root, self.re, self.output_mode);
            if !lines.is_empty() {
                if !self.out.is_empty() {
                    self.out.push('\n');
                }
                self.out.push_str(&lines);
                self.match_count += 1;
            }
        }
        Ok(())
    }
}

fn grep_file(path: &str, root: &str, re: &Regex, output_mode: &str) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    if meta.is_dir() || meta.len() > GREP_MAX_BYTES {
        return String::new();
    }
    let Ok(mut data) = std::fs::read(path) else {
        return String::new();
    };
    data.truncate(GREP_MAX_BYTES as usize);
    let rel = go_path::rel(root, path).unwrap_or_else(|_| path.to_string());
    let text = lossy_per_byte(&data);
    let mut out = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if re.is_match(line) {
            out.push_str(&rel);
            if output_mode == "files_with_matches" || output_mode == "files" {
                out.push('\n');
                break;
            }
            out.push_str(&format!(":{}:{line}\n", index + 1));
        }
    }
    out.trim_end_matches('\n').to_string()
}

fn truncate_output(text: &str) -> String {
    if text.len() <= GREP_MAX_OUTPUT {
        return text.to_string();
    }
    let lines: Vec<&str> = text.split('\n').take(GREP_MAX_MATCHES).collect();
    let joined = lines.join("\n");
    let kept = if joined.len() > GREP_MAX_OUTPUT {
        lossy_per_byte(&joined.as_bytes()[..GREP_MAX_OUTPUT])
    } else {
        joined
    };
    format!("{kept}\n...[truncated]")
}
