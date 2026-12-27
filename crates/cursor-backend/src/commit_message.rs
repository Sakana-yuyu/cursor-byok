//! The pure parts of commit-message generation (Go `commit_message.go`):
//! the language rule, trimming of the inputs, the prompt layout and the
//! clean-up of what the model returns.

use crate::skill_store::go_lower;

pub const DIFF_TOTAL_LIMIT: usize = 120_000;
pub const SINGLE_DIFF_LIMIT: usize = 40_000;
pub const PREVIOUS_COMMIT_LIMIT: usize = 12;
pub const EXPLICIT_CONTEXT_LIMIT: usize = 20_000;

const RULE_TAIL: &str = "This rule overrides all previous commit message examples and any other language preference. Keep code identifiers, file names, API names and original error text unchanged. Return only the commit message text.";

/// The rule appended to the system prompt for a language code. An empty,
/// `auto` or unknown code falls back to Chinese.
pub fn language_hard_prompt(language: &str) -> String {
    let rule = match go_lower(language.trim()).as_str() {
        "en-us" => "English",
        "ja-jp" => "Japanese (日本語)",
        "ru-ru" => "Russian (Русский)",
        _ => "Simplified Chinese (简体中文)",
    };
    format!(
        "Mandatory language rule: The commit message title and body MUST be written in {rule}. {RULE_TAIL}"
    )
}

/// `value` trimmed and cut to `limit` characters.
pub fn truncate_text(value: &str, limit: usize) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || limit == 0 {
        return String::new();
    }
    match trimmed.char_indices().nth(limit) {
        None => trimmed.to_owned(),
        Some((end, _)) => format!("{}\n...[truncated]", trimmed[..end].trim()),
    }
}

/// The diffs that fit the total budget, each cut to the single-diff limit.
pub fn truncate_diffs(input: &[String], total_limit: usize, single_limit: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut remaining = total_limit as i64;
    for raw in input {
        let diff = raw.trim();
        if diff.is_empty() || remaining <= 0 {
            continue;
        }
        let limit = single_limit.min(remaining as usize);
        let truncated = truncate_text(diff, limit);
        if truncated.is_empty() {
            continue;
        }
        remaining -= truncated.chars().count() as i64;
        result.push(truncated);
    }
    result
}

/// The earlier commit messages as list lines, at most `limit` of them.
pub fn truncate_previous_commits(input: &[String], limit: usize) -> Vec<String> {
    let mut result = Vec::new();
    if limit == 0 {
        return result;
    }
    for raw in input {
        let value = raw.trim();
        if value.is_empty() {
            continue;
        }
        result.push(format!("- {value}"));
        if result.len() >= limit {
            break;
        }
    }
    result
}

/// The user message of the request. `context_json` is already cut.
pub fn user_prompt(previous: &[String], context_json: &str, diffs: &[String]) -> String {
    let mut sections = vec!["Generate a Git commit message for the following changes.".to_owned()];
    if !previous.is_empty() {
        sections.push(format!("Recent commit messages:\n{}", previous.join("\n")));
    }
    if !context_json.is_empty() {
        sections.push(format!("Explicit context:\n{context_json}"));
    }
    let diff_sections: Vec<String> = diffs
        .iter()
        .enumerate()
        .map(|(index, diff)| format!("--- Diff {} ---\n{diff}", index + 1))
        .collect();
    sections.push(format!("Diffs:\n{}", diff_sections.join("\n\n")));
    sections.join("\n\n")
}

/// The system message: the asset text and the language rule.
pub fn system_prompt(asset: &str, language: &str) -> Result<String, String> {
    if asset.trim().is_empty() {
        return Err("commit prompt asset is empty".into());
    }
    Ok(format!(
        "{}\n\n{}",
        asset.trim(),
        language_hard_prompt(language)
    ))
}

/// Go `marshalCommitMessageExplicitContext`: the explicit context as
/// protojson with `UseProtoNames` — snake_case field names — truncated to
/// the limit. No context marshals to nothing.
pub fn marshal_explicit_context(
    context: Option<&cursor_proto::aiserver::v1::ExplicitContext>,
) -> Result<String, String> {
    let Some(context) = context else {
        return Ok(String::new());
    };
    let payload = cursor_proto::to_json_proto_names(context)
        .map_err(|error| format!("marshal explicit context failed: {error}"))?;
    Ok(truncate_text(&payload.to_string(), EXPLICIT_CONTEXT_LIMIT))
}

/// One message of the pair the commit prompt is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
}

/// Go `buildCommitMessagePrompt` without the service: the asset read and
/// the two messages assembled. `diffs` are the caller's already-truncated
/// diffs, `previous` the request's commit messages — the truncation to the
/// limit happens here as Go does it inside the build.
pub fn build_prompt(
    language: &str,
    previous: &[String],
    context: Option<&cursor_proto::aiserver::v1::ExplicitContext>,
    diffs: &[String],
) -> Result<Vec<Message>, String> {
    let asset = cursor_core::prompt::read_commit_prompt()?;
    let system = system_prompt(&asset, language)?;
    let previous = truncate_previous_commits(previous, PREVIOUS_COMMIT_LIMIT);
    let context_json = marshal_explicit_context(context)?;
    Ok(vec![
        Message {
            role: "system".into(),
            content: system,
        },
        Message {
            role: "user".into(),
            content: user_prompt(&previous, &context_json, diffs),
        },
    ])
}

/// The text without a surrounding code fence.
pub fn strip_code_fence(value: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_owned();
    }
    let mut lines: Vec<&str> = trimmed.split('\n').collect();
    if lines.len() < 2 {
        return trimmed.to_owned();
    }
    lines.remove(0);
    if lines
        .last()
        .is_some_and(|last| last.trim().starts_with("```"))
    {
        lines.pop();
    }
    lines.join("\n").trim().to_owned()
}

/// What the model returned, without a fence or a leading label.
pub fn clean_generated(value: &str) -> String {
    const PREFIXES: [&str; 3] = ["commit message:", "git commit message:", "message:"];
    let mut result = strip_code_fence(value.trim());
    loop {
        let lower = go_lower(result.trim());
        let Some(matched) = PREFIXES.iter().find(|prefix| lower.starts_with(**prefix)) else {
            break;
        };
        // Go cuts the original at the length of the lower-cased match.
        let bytes = result.as_bytes();
        let cut = matched.len().min(bytes.len());
        result = String::from_utf8_lossy(&bytes[cut..]).trim().to_owned();
    }
    result.trim().to_owned()
}

/// The first line that is not blank, trimmed.
pub fn first_line(value: &str) -> String {
    value
        .split('\n')
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}
