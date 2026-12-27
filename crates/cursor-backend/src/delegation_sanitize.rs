//! Text from a delegated worker made fit to show a supervisor or a user:
//! secrets, paths and long numbers taken out (Go `sanitizeNarrativeText` in
//! `delegation/loop_detector.go`).
//!
//! Go's regular expressions are ASCII for `\b`, `\s` and `\d`, so those are
//! spelled out here instead of using the Unicode classes of the `regex` crate.

use std::sync::LazyLock;

use regex::Regex;

use crate::go_path;

const MAX_PATH_TAIL_SEGMENTS: usize = 5;
const SP: &str = r"\t\n\x0c\r ";

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a fixed pattern")
}

static PATH_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?i)(?:[a-z]:[\\/][^,{SP};]+|/(?:[^/{SP};]+/)*[^,{SP};]+|(?:\.{{0,2}}[\\/])?[a-z0-9_.-]+(?:[\\/][a-z0-9_. -]+)+)"
    ))
});
static UUID_LIKE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u:\b)[0-9a-f]{8,}(?-u:\b)"));
static LONG_DIGIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u:\b)[0-9]{3,}(?-u:\b)"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("[{SP}]+")));
static SENSITIVE_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?i)((?:access[{SP}_-]*tokens?|api[{SP}_-]*keys?|authorization(?:[{SP}_-]*headers?)?|proxy[{SP}_-]*authorization|bearer|secret|password|private[{SP}_-]*key|token|key)[{SP}]*[:=][{SP}]*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\r\n,;]+)"#
    ))
});
static SENSITIVE_AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?i)((?:(?-u:\b)authorization(?:[{SP}_-]*headers?)?(?-u:\b))[{SP}]+(?:bearer|basic)[{SP}]+)[^\r\n,;]+"
    ))
});
static SENSITIVE_SCHEME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?i)(?-u:\b)(?:bearer|basic)(?-u:\b)[{SP}]+[^\r\n,;]+"
    ))
});
static CREDENTIAL_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)(?:(?-u:\b)(?:sk|rk|pk|ghp|github_pat|xox[baprs]-|AIza|AKIA)[a-z0-9_-]{8,}(?-u:\b)|(?-u:\b)eyJ[a-z0-9_-]{10,}\.[a-z0-9_-]{10,}\.[a-z0-9_-]{10,}(?-u:\b))",
    )
});

fn to_native(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

fn to_slash(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

fn separator() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

pub(crate) fn rooted_or_volume_relative(raw: &str) -> bool {
    let portable = raw.trim().replace('\\', "/");
    if portable.starts_with('/') {
        return true;
    }
    let bytes = portable.as_bytes();
    bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
}

fn summarize_absolute(path: &str) -> String {
    let cleaned = go_path::clean(path.trim());
    if cleaned.is_empty() {
        return String::new();
    }
    let volume = go_path::volume_name(&cleaned);
    let mut rest = cleaned.as_str();
    if !volume.is_empty() {
        rest = rest.strip_prefix(volume.as_str()).unwrap_or(rest);
    }
    let rest = rest.strip_prefix(separator()).unwrap_or(rest);
    if rest.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = rest.split(separator()).collect();
    let parts = if parts.len() > MAX_PATH_TAIL_SEGMENTS {
        &parts[parts.len() - MAX_PATH_TAIL_SEGMENTS..]
    } else {
        &parts[..]
    };
    to_slash(&go_path::join(parts))
}

/// A path reduced to what it says about the workspace: relative to it when
/// inside, otherwise its last few segments under `..`.
pub fn normalize_path(raw: &str, workspace_hint: &str) -> String {
    let trimmed = raw
        .trim_matches(|c| "\"'[]()<>".contains(c))
        .trim()
        .trim_end_matches(['.', ',', ':', ';']);
    let raw = trimmed;
    if raw.is_empty() {
        return String::new();
    }
    let rooted = rooted_or_volume_relative(raw);
    let mut cleaned = go_path::clean(&to_native(raw));
    let workspace_root = go_path::clean(workspace_hint.trim());
    let mut handled = false;
    if workspace_root != "." && !workspace_root.is_empty() && go_path::is_abs(&cleaned) {
        handled = true;
        let outside = format!("..{}", separator());
        match go_path::rel(&workspace_root, &cleaned) {
            Ok(rel) if rel != ".." && !rel.starts_with(&outside) => cleaned = rel,
            _ => cleaned = go_path::join(&["..", &summarize_absolute(&cleaned)]),
        }
    }
    if rooted && !handled {
        cleaned = go_path::join(&["..", &summarize_absolute(raw)]);
    }
    if go_path::is_abs(&cleaned) {
        cleaned = go_path::join(&["..", &summarize_absolute(&cleaned)]);
    }
    let cleaned = to_slash(&cleaned);
    let cleaned = cleaned.strip_prefix("./").unwrap_or(&cleaned);
    let cleaned = cleaned.strip_prefix('/').unwrap_or(cleaned);
    cleaned.trim().to_owned()
}

/// The text with credentials, paths, ids and long numbers replaced, and
/// whitespace collapsed.
pub fn sanitize_text(value: &str, workspace_hint: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    let mut value = SENSITIVE_HEADER
        .replace_all(value, "${1}<redacted>")
        .into_owned();
    value = SENSITIVE_AUTHORIZATION
        .replace_all(&value, "${1}<redacted>")
        .into_owned();
    value = SENSITIVE_SCHEME
        .replace_all(&value, "<redacted>")
        .into_owned();
    value = CREDENTIAL_LIKE
        .replace_all(&value, "<redacted>")
        .into_owned();
    let hint = workspace_hint.trim();
    let matches: Vec<String> = PATH_TOKEN
        .find_iter(&value)
        .map(|found| found.as_str().to_owned())
        .collect();
    for found in matches {
        let mut safe = normalize_path(&found, hint);
        if safe.is_empty() {
            safe = "<path>".into();
        }
        value = value.replace(&found, &safe);
    }
    value = UUID_LIKE.replace_all(&value, "<id>").into_owned();
    value = LONG_DIGIT.replace_all(&value, "<n>").into_owned();
    value = SPACES.replace_all(&value, " ").into_owned();
    value.trim().to_owned()
}

/// What a worker's failure is reported as: the sanitized text, or a stock
/// message when nothing is left.
pub fn sanitize_error(message: &str, workspace_hint: &str) -> String {
    match sanitize_text(message, workspace_hint) {
        text if text.is_empty() => "delegated operation failed".into(),
        text => text,
    }
}

/// The first thing in `text` that reads as a path, if there is one.
pub(crate) fn first_path_token(text: &str) -> Option<String> {
    PATH_TOKEN.find(text).map(|found| found.as_str().to_owned())
}

/// Everything in `text` that reads as a path, in order.
pub(crate) fn path_tokens(text: &str) -> Vec<String> {
    PATH_TOKEN
        .find_iter(text)
        .map(|found| found.as_str().to_owned())
        .collect()
}
