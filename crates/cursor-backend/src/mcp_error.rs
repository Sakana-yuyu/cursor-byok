//! The text of an MCP runtime failure with what could identify a secret
//! taken out of it (Go `sanitizeMCPRuntimeError`).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::{NoExpand, Regex};

use crate::go_fmt::quoted;
use crate::go_url;
use crate::mcp_scanner::McpServerConfig;
use crate::skill_store::go_lower;

/// The most runes of a failure that are kept.
pub const MAX_RUNTIME_ERROR_RUNES: usize = 512;

static URL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[A-Za-z][A-Za-z0-9+.\-]*://[^\t\n\x0C\r "'<>]+"#).expect("valid pattern")
});

fn is_unreserved(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~')
}

fn percent(out: &mut String, c: u8) {
    out.push_str(&format!("%{c:02X}"));
}

/// Go's `url.QueryEscape`.
fn query_escape(text: &str) -> String {
    let mut out = String::new();
    for &c in text.as_bytes() {
        if is_unreserved(c) {
            out.push(c as char);
        } else if c == b' ' {
            out.push('+');
        } else {
            percent(&mut out, c);
        }
    }
    out
}

/// Go's `url.PathEscape`.
fn path_escape(text: &str) -> String {
    let mut out = String::new();
    for &c in text.as_bytes() {
        if is_unreserved(c) || matches!(c, b'$' | b'&' | b'+' | b'=' | b':' | b'@') {
            out.push(c as char);
        } else {
            percent(&mut out, c);
        }
    }
    out
}

/// Go's `url.QueryUnescape`; `None` for a bad escape.
fn query_unescape(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes.get(i + 1..i + 3)?;
                let digit = |c: u8| (c as char).to_digit(16);
                out.push((digit(hex[0])? * 16 + digit(hex[1])?) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// The values of a query, those Go can read.
fn query_values(raw_query: &str) -> Vec<String> {
    let mut values = Vec::new();
    for pair in raw_query.split('&') {
        if pair.contains(';') || pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if query_unescape(key).is_none() {
            continue;
        }
        if let Some(value) = query_unescape(value) {
            values.push(value);
        }
    }
    values
}

/// `strconv.Quote` and `strconv.QuoteToASCII` without their quotes.
fn quote_inner(text: &str, ascii: bool) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if !ascii || c.is_ascii() {
            let q = quoted(&c.to_string());
            out.push_str(&q[1..q.len() - 1]);
        } else if u32::from(c) < 0x10000 {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            out.push_str(&format!("\\U{:08x}", u32::from(c)));
        }
    }
    out
}

pub fn truncate_runtime(message: &str) -> String {
    truncate_inner(message)
}

fn truncate_inner(message: &str) -> String {
    if message.chars().count() <= MAX_RUNTIME_ERROR_RUNES {
        return message.to_owned();
    }
    let kept: String = message.chars().take(MAX_RUNTIME_ERROR_RUNES).collect();
    format!("{kept}...")
}

/// `message` for the log: addresses and anything the configuration holds
/// secret are replaced.
pub fn sanitize_runtime_error(message: &str, config: &McpServerConfig) -> String {
    let mut message = URL_PATTERN
        .replace_all(message, NoExpand("[redacted-url]"))
        .into_owned();
    let mut redactions: Vec<String> = Vec::new();
    let mut add = |values: &[&str]| {
        for value in values {
            let value = value.trim();
            if value.is_empty() || matches!(value, "." | "/" | "\\") {
                continue;
            }
            redactions.push(value.to_owned());
        }
    };
    let mut add_secret = |values: &[&str]| {
        for value in values {
            add(&[
                value,
                &query_escape(value),
                &path_escape(value),
                &quote_inner(value, false),
                &quote_inner(value, true),
            ]);
        }
    };
    let raw_url = config.url.trim();
    add_secret(&[raw_url]);
    if let Ok(parsed) = go_url::parse(raw_url) {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let escaped = text(&parsed.escaped_path());
        let parts = [
            text(&parsed.path),
            text(&parsed.raw_path),
            escaped,
            text(&parsed.raw_query),
            text(&parsed.fragment),
        ];
        for part in &parts {
            add_secret(&[part]);
        }
        if parsed.has_user {
            add_secret(&[&parsed.userinfo_string(), &text(&parsed.username)]);
            if let Some(password) = &parsed.password {
                add_secret(&[&text(password)]);
            }
        }
        for value in query_values(&text(&parsed.raw_query)) {
            add_secret(&[&value]);
        }
    }
    for value in config
        .env
        .values()
        .chain(config.headers.values())
        .chain(config.args.iter())
    {
        add_secret(&[value]);
    }
    let mut seen = HashSet::new();
    let mut unique: Vec<String> = redactions
        .into_iter()
        .filter(|value| seen.insert(go_lower(value)))
        .collect();
    unique.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for value in unique {
        if let Ok(pattern) = Regex::new(&format!("(?i){}", regex::escape(&value))) {
            message = pattern
                .replace_all(&message, NoExpand("[redacted]"))
                .into_owned();
        }
    }
    truncate_runtime(&message)
}
