//! Request-shape quirks of OpenAI-compatible providers.

use std::sync::LazyLock;

use cursor_core::{modelchannel, modelcontext};
use regex::Regex;

/// Models that reject `max_tokens` on OpenAI's own endpoint.
static COMPLETION_TOKEN_MODELS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(o[0-9]|gpt-5)").expect("pattern compiles"));

/// Kinds a user may set explicitly; `openai` turns every quirk off.
const EXPLICIT_KINDS: [&str; 12] = [
    "openai",
    "copilot",
    "deepseek",
    "xai",
    "kimi",
    "openrouter",
    "siliconflow",
    "zhipu",
    "qwen",
    "mimo",
    "minimax",
    "stepfun",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderCompatibility {
    /// Empty for the default OpenAI behaviour.
    pub kind: String,
    pub prompt_cache_key: bool,
    /// How to switch thinking off; empty if the provider cannot.
    pub thinking_disable_kind: &'static str,
    pub strip_private_fields: bool,
    pub filter_responses_tools: bool,
    pub drop_responses_fields: bool,
    pub drop_grok_sampling: bool,
    pub allow_responses_eof_fallback: bool,
    /// `max_tokens` or `max_completion_tokens`.
    pub max_tokens_field: &'static str,
}

fn is_official_openai(base_url: &str) -> bool {
    let host = modelchannel::url_host_for_protocol(base_url.to_string()).unwrap_or_default();
    match host.as_str() {
        "api.openai.com" => true,
        "chatgpt.com" => modelchannel::url_path_for_protocol(base_url.to_string())
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_lowercase()
            .starts_with("/backend-api/codex"),
        _ => false,
    }
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

/// Guesses the provider from the URL and model names.
fn detect(base: &str, model: &str) -> &'static str {
    let signal = format!("{base} {model}");
    let has = |needles: &[&str]| contains_any(&signal, needles);
    // Relays that forward GLM reject the `thinking` field, so the model name
    // alone only counts on Zhipu's own hosts.
    let official_zhipu = contains_any(base, &["bigmodel.cn", "bigmodel.com", "z.ai", "zhipuai.ai"])
        || base.contains("open.bigmodel");
    match () {
        _ if has(&["githubcopilot", "copilot"]) => "copilot",
        _ if has(&["deepseek"]) => "deepseek",
        _ if has(&["api.x.ai"]) || model.contains("grok") => "xai",
        _ if has(&["kimi", "moonshot"]) => "kimi",
        _ if has(&["openrouter"]) => "openrouter",
        _ if has(&["siliconflow"]) => "siliconflow",
        _ if has(&["bigmodel", "z.ai", "zhipu"]) || (model.contains("glm") && official_zhipu) => {
            "zhipu"
        }
        _ if has(&["dashscope", "qwen", "aliyun", "bailian"]) => "qwen",
        _ if has(&["xiaomimimo", "mimo"]) => "mimo",
        _ if has(&["minimax"]) => "minimax",
        _ if has(&["stepfun", "step-"]) => "stepfun",
        _ => "",
    }
}

fn supports_reasoning_none(model: &str) -> bool {
    let normalized = modelcontext::normalize_model_id(model.to_string()).unwrap_or_default();
    let capability = || {
        modelcontext::lookup(model.to_string())
            .ok()
            .and_then(|found| found.get("Capability").cloned())
            .filter(|capability| !capability.is_null())
    };
    let efforts = |capability: &serde_json::Value| -> Vec<String> {
        serde_json::from_value(capability["ReasoningEfforts"].clone()).unwrap_or_default()
    };
    if normalized.starts_with("gpt-6") {
        // Some variants reject `none`; trust the catalog where it says.
        if let Some(capability) = capability() {
            let listed = efforts(&capability);
            if capability["Source"] == "builtin_catalog" && !listed.is_empty() {
                return listed.iter().any(|effort| effort == "none");
            }
        }
        return true;
    }
    if normalized.starts_with("grok") {
        return capability().is_some_and(|c| efforts(&c).iter().any(|effort| effort == "none"));
    }
    if model.contains("gpt-5.1") {
        return true;
    }
    model.strip_prefix("gpt-5.").is_some_and(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<i64>().is_ok_and(|minor| minor >= 1)
    })
}

fn thinking_disable_kind(kind: &str, model: &str) -> &'static str {
    match kind {
        "kimi" if model.contains("kimi-k2.7-code") => "",
        "kimi" | "deepseek" | "zhipu" | "mimo" | "minimax" => "thinking_type",
        "openrouter" => "reasoning_object_none",
        "siliconflow" | "qwen" => "enable_thinking",
        "stepfun" if model.contains("2603") => "reasoning_none",
        "stepfun" => "thinking_type",
        _ if supports_reasoning_none(model) => "reasoning_none",
        _ => "",
    }
}

/// The policy for a channel. `explicit_kind` is its `compatibilityKind`
/// setting, which wins over detection when it is a known value.
pub fn classify(base_url: &str, model_id: &str, explicit_kind: &str) -> ProviderCompatibility {
    let base = base_url.trim().to_lowercase();
    let model = model_id.trim().to_lowercase();
    let explicit = explicit_kind.trim().to_lowercase();
    let official = is_official_openai(base_url);
    let kind = if EXPLICIT_KINDS.contains(&explicit.as_str()) {
        if explicit == "openai" { "" } else { &explicit }
    } else if official {
        ""
    } else {
        detect(&base, &model)
    };

    let mut policy = ProviderCompatibility {
        kind: kind.to_string(),
        // Most compatible services use it or ignore it, and it improves the
        // prefix cache hit rate. Copilot rejects unknown fields.
        prompt_cache_key: kind != "copilot",
        thinking_disable_kind: thinking_disable_kind(kind, &model),
        allow_responses_eof_fallback: !official,
        max_tokens_field: if kind.is_empty() && COMPLETION_TOKEN_MODELS.is_match(&model) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        },
        ..Default::default()
    };
    policy.strip_private_fields = matches!(kind, "copilot" | "deepseek" | "xai");
    if kind == "xai" {
        policy.filter_responses_tools = true;
        policy.drop_responses_fields = true;
        policy.drop_grok_sampling = model.contains("grok-4");
    }
    policy
}

/// Removes provider-private `_` fields. Property names inside a JSON Schema
/// are data and are kept.
pub fn strip_private_fields(value: &mut serde_json::Value) {
    strip_at(value, false);
}

fn strip_at(value: &mut serde_json::Value, keep_keys: bool) {
    match value {
        serde_json::Value::Object(object) => {
            object.retain(|key, _| keep_keys || !key.starts_with('_'));
            for (key, child) in object {
                let keep = keep_keys || key == "properties" || key == "patternProperties";
                strip_at(child, keep);
            }
        }
        serde_json::Value::Array(items) => {
            items.iter_mut().for_each(|item| strip_at(item, keep_keys))
        }
        _ => {}
    }
}
