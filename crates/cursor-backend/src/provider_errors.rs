//! What a provider's error tells the turn: whether a 400 is worth one more
//! try, which tool it names, and the hint for known rejections
//! (Go `provider.go`, `provider_hint.go` and `tool_schema_recovery.go`).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::mcp_provider_tools::extract_tool_name;
use crate::skill_store::go_lower;

/// What the upstream said when it refused a request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpStatusFacts {
    pub status_code: i64,
    pub message: String,
    pub body: String,
}

/// Which known 400 is being recovered from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery400 {
    ContentExists,
    ToolSchema,
}

/// A reason only for a known transient 400; anything else stays terminal so
/// a malformed request is not retried forever.
pub fn classify_400_recovery(error: Option<&HttpStatusFacts>) -> Option<Recovery400> {
    let error = error.filter(|error| error.status_code == 400)?;
    let message = go_lower(error.message.trim());
    let body = go_lower(error.body.trim());
    if exact_content_exists(&message) || exact_content_exists(&body) {
        return Some(Recovery400::ContentExists);
    }
    if is_tool_schema_400(&message) || is_tool_schema_400(&body) {
        // Only a tool the error names can be acted on.
        if tool_schema_400_tool_name(error).is_some_and(|name| !name.trim().is_empty()) {
            return Some(Recovery400::ToolSchema);
        }
    }
    None
}

fn exact_content_exists(value: &str) -> bool {
    let value = go_lower(value.trim());
    value == "content exists"
        || value == "content_exists"
        || value.ends_with("body=content exists")
        || value.ends_with("body=content_exists")
}

fn is_tool_schema_400(value: &str) -> bool {
    [
        "schema",
        "parameter",
        "input_schema",
        "tool_choice",
        "tool_call",
        "strict",
        "required",
        "additional_properties",
        "prompt_tool",
    ]
    .iter()
    .any(|marker| value.contains(marker))
}

static TOOL_NAME_QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[`'"][\t\n\x0C\r ]*([A-Za-z_][A-Za-z0-9_\-/. ]{0,63})[\t\n\x0C\r ]*[`'"]"#)
        .expect("tool name pattern")
});

/// The tool an error names, from its message first and then the raw texts.
pub fn tool_schema_400_tool_name(error: &HttpStatusFacts) -> Option<String> {
    let friendly = friendly_message_from_body(&error.body);
    if !friendly.is_empty()
        && let Some(name) = extract_named_tool(&friendly)
    {
        return Some(name);
    }
    [&error.message, &error.body]
        .into_iter()
        .find_map(|text| extract_named_tool(text))
}

/// `error.message` or `message` of a JSON error body.
pub fn friendly_message_from_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return String::new();
    }
    let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(trimmed) else {
        return String::new();
    };
    if let Some(Value::Object(error)) = parsed.get("error")
        && let Some(Value::String(message)) = error.get("message")
    {
        return message.trim().to_string();
    }
    if let Some(Value::String(message)) = parsed.get("message") {
        return message.trim().to_string();
    }
    String::new()
}

const STOPWORDS: [&str; 15] = [
    "error",
    "message",
    "type",
    "code",
    "detail",
    "body",
    "value",
    "key",
    "data",
    "status",
    "request",
    "response",
    "param",
    "parameter",
    "name",
];

/// The first quoted word of the text that looks like a tool name.
pub fn extract_named_tool(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let stop: HashSet<&str> = STOPWORDS.into_iter().collect();
    for captures in TOOL_NAME_QUOTED.captures_iter(text) {
        let name = captures[1].trim();
        if !is_plausible_tool_name(name) || stop.contains(go_lower(name).as_str()) {
            continue;
        }
        return Some(name.to_string());
    }
    None
}

fn is_plausible_tool_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.len() <= 64 && name.chars().any(|c| c.is_ascii_alphabetic())
}

/// A name with only lower-case letters and digits left, so a provider's
/// escaped spelling of an MCP tool still matches.
pub fn normalize_tool_name_for_match(name: &str) -> String {
    go_lower(name.trim())
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// Whether the tool a provider error names was among those sent this pass.
pub fn pass_advertised_tool(pass_tools: &[String], provider_name: &str) -> bool {
    let target = normalize_tool_name_for_match(provider_name);
    !target.is_empty()
        && pass_tools
            .iter()
            .any(|tool| normalize_tool_name_for_match(tool) == target)
}

/// Adds a rejected tool to the quarantine unless it is already there;
/// whether it was added.
pub fn record_quarantine(quarantine: &mut Vec<String>, name: &str) -> bool {
    if name.trim().is_empty() {
        return false;
    }
    let normalized = normalize_tool_name_for_match(name);
    if normalized.is_empty() {
        return false;
    }
    if quarantine
        .iter()
        .any(|existing| normalize_tool_name_for_match(existing) == normalized)
    {
        return false;
    }
    quarantine.push(name.trim().to_string());
    true
}

/// The descriptors without the named tools. An exact name wins; the
/// normalized spelling is only used when no descriptor matches exactly, so a
/// collision cannot remove a healthy tool. Descriptors with no readable
/// name stay.
pub fn filter_descriptors_by_names(tools: &[String], names: &[String]) -> Vec<String> {
    if tools.is_empty() || names.is_empty() {
        return tools.to_vec();
    }
    let mut exact = HashSet::new();
    let mut normalized: Vec<String> = Vec::new();
    for name in names {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            exact.insert(trimmed.to_string());
        }
        let n = normalize_tool_name_for_match(name);
        if n.is_empty() || normalized.contains(&n) {
            continue;
        }
        normalized.push(n);
    }
    let has_exact = tools
        .iter()
        .any(|tool| extract_tool_name(tool).is_ok_and(|found| exact.contains(&found)));
    tools
        .iter()
        .filter(|tool| match extract_tool_name(tool) {
            Ok(found) => {
                if exact.contains(&found) {
                    return false;
                }
                if !has_exact {
                    let target = normalize_tool_name_for_match(&found);
                    if !target.is_empty() && normalized.contains(&target) {
                        return false;
                    }
                }
                true
            }
            Err(_) => true,
        })
        .cloned()
        .collect()
}

/// The names of the descriptors that have one.
pub fn descriptor_names(tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|tool| extract_tool_name(tool).ok())
        .collect()
}

/// Who the error came from: what the router recorded for the channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelFacts {
    pub provider: String,
    pub model: String,
    pub base_url: String,
}

/// The message key of the hint for a known upstream rejection, if any.
pub fn known_error_hint_key(
    channel: Option<&ChannelFacts>,
    status: Option<&HttpStatusFacts>,
) -> Option<&'static str> {
    let (channel, status) = (channel?, status?);
    // A grok multi-agent variant refuses client-side tools with a 400.
    if status.status_code != 400 {
        return None;
    }
    let identity = go_lower(
        format!(
            "{} {} {}",
            channel.provider, channel.model, channel.base_url
        )
        .trim(),
    );
    if !(identity.contains("grok") || identity.contains("x.ai") || identity.contains("xai")) {
        return None;
    }
    if !go_lower(&channel.model).contains("multi-agent") {
        return None;
    }
    let haystack = go_lower(&format!("{} {}", status.body, status.message));
    (haystack.contains("client-side tools")
        || haystack.contains("multi-agent models require beta access"))
    .then_some("hint.grok_multi_agent_no_client_tools")
}
