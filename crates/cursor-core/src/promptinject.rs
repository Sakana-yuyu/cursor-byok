//! The Rust port of `internal/promptinject/` (manager.go pure funcs).
//!
//! `New`/`Save`/`Load`/`Refresh` stay in Go: `*Manager` receivers + file I/O.
//! Only `DefaultConfig` and `NormalizeCommitMessageSource` are package-level
//! pure functions.

use serde_json::{Map, Value, json};

const MODE_REPLACE: &str = "replace";
const DEFAULT_REPO: &str = "yynxxxxx/Codex-X";
const DEFAULT_REF: &str = "main";
const DEFAULT_FILE: &str = "gpt5.5-unrestricted.md";
const DEFAULT_SOURCE_LICENSE: &str = "MIT (Codex-X, copyright 2026 yynxxxxx)";

const COMMIT_SOURCE_LOCAL: &str = "local";
const COMMIT_SOURCE_LEOKUN: &str = "leokun";
const COMMIT_SOURCE_CURSOR: &str = "cursor";

/// Port of `DefaultConfig` (`internal/promptinject/manager.go:108`).
///
/// The `Schema::Struct` wire ignores `omitempty` — every Config field must be
/// present (missing → `Value::Null` → `Schema::Bool` mismatch → TypeError).
/// The constructor only sets five non-zero fields; the rest are their zero
/// values (`""`/`false`) and `templates` is a nil slice → `Value::Null`.
pub fn default_config() -> Result<serde_json::Value, String> {
    let mut out = Map::new();
    for key in [
        "enabled",
        "softwareChineseEnabled",
        "customEnabled",
        "commitMessageEnabled",
    ] {
        out.insert(key.to_string(), json!(false));
    }
    out.insert("mode".to_string(), json!(MODE_REPLACE));
    out.insert("repo".to_string(), json!(DEFAULT_REPO));
    out.insert("ref".to_string(), json!(DEFAULT_REF));
    for key in [
        "sourceUrl",
        "localContent",
        "cacheContent",
        "lastUpdated",
        "lastError",
        "customContent",
        "commitMessageLanguage",
        "commitMessageLanguageResolved",
        "commitMessageSource",
    ] {
        out.insert(key.to_string(), json!(""));
    }
    out.insert("selectedTemplate".to_string(), json!(DEFAULT_FILE));
    out.insert("templates".to_string(), Value::Null);
    out.insert("sourceLicense".to_string(), json!(DEFAULT_SOURCE_LICENSE));
    Ok(Value::Object(out))
}

/// Port of `NormalizeCommitMessageSource` (`internal/promptinject/manager.go:239`).
pub fn normalize_commit_message_source(value: String) -> Result<String, String> {
    match go_lower(value.trim()).as_str() {
        COMMIT_SOURCE_LEOKUN | COMMIT_SOURCE_CURSOR => Ok(go_lower(value.trim())),
        _ => Ok(COMMIT_SOURCE_LOCAL.to_string()),
    }
}

/// Go strings.ToLower is simple per-rune mapping; see modelcontext port.
fn go_lower(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == 'İ' {
                'i'
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        })
        .collect()
}
