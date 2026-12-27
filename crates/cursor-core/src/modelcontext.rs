//! The Rust port of `internal/modelcontext/`.

use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const MODELS_JSON: &str = include_str!("../../../internal/modelcontext/models.json");

// ---------- capability catalog ----------

struct Pricing {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    currency: String,
    source: String,
}

struct Capability {
    display_name: String,
    source: String,
    context_window_tokens: i64,
    max_output_tokens: i64,
    supports_vision: bool,
    supports_audio: bool,
    supports_tools: bool,
    supports_thinking: bool,
    reasoning_efforts: Vec<String>,
    pricing: Option<Pricing>,
}

struct Rule {
    pattern_str: String,
    pattern: Regex,
    capability: Capability,
}

fn opt_f64(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// Port of `mustLoadCapabilityRules` (`catalog.go:86`): parse embedded models.json
/// and compile every pattern once; first-match-wins order preserved.
static CAPABILITY_RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let doc: Value =
        serde_json::from_str(MODELS_JSON).expect("modelcontext: bad embedded models.json");
    let mut rules = Vec::new();
    for raw in doc["rules"].as_array().expect("rules must be an array") {
        let pattern_str = raw["pattern"].as_str().unwrap_or("").to_string();
        let pattern = Regex::new(&pattern_str)
            .unwrap_or_else(|e| panic!("modelcontext: invalid pattern {pattern_str:?}: {e}"));
        let pricing = raw
            .get("pricing")
            .filter(|p| !p.is_null())
            .map(|p| Pricing {
                input: opt_f64(&p["input"]),
                output: opt_f64(&p["output"]),
                cache_read: opt_f64(&p["cacheRead"]),
                cache_write: opt_f64(&p["cacheWrite"]),
                currency: p["currency"].as_str().unwrap_or("").to_string(),
                source: p["source"].as_str().unwrap_or("").to_string(),
            });
        let mut source = raw["source"].as_str().unwrap_or("").to_string();
        if source.is_empty() {
            source = "builtin_catalog".to_string();
        }
        rules.push(Rule {
            pattern_str,
            pattern,
            capability: Capability {
                display_name: raw["displayName"].as_str().unwrap_or("").to_string(),
                source,
                context_window_tokens: raw["contextWindowTokens"].as_i64().unwrap_or(0),
                max_output_tokens: raw["maxOutputTokens"].as_i64().unwrap_or(0),
                supports_vision: raw["supportsVision"].as_bool().unwrap_or(false),
                supports_audio: raw["supportsAudio"].as_bool().unwrap_or(false),
                supports_tools: raw["supportsTools"].as_bool().unwrap_or(false),
                supports_thinking: raw["supportsThinking"].as_bool().unwrap_or(false),
                reasoning_efforts: raw["reasoningEfforts"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
                pricing,
            },
        });
    }
    if rules.is_empty() {
        panic!("modelcontext: embedded models.json contains no rules");
    }
    rules
});

/// Go's `strings.ToLower` applies the *simple* per-rune case mapping, while
/// Rust's `str::to_lowercase` uses full Unicode mappings (İ→i̇, word-final
/// Σ→ς). `go_lower` reproduces Go's behaviour for the differences that show
/// up here: Go lowercases Σ→σ unconditionally and İ→i.
fn go_lower(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            'İ' => 'i',
            _ => c.to_lowercase().next().unwrap_or(c),
        })
        .collect()
}

/// Port of `normalizeFullModelID` (`catalog.go:177`).
fn normalize_full_model_id(value: &str) -> String {
    let n = go_lower(value.trim());
    let n = n.strip_prefix("models/").unwrap_or(&n);
    n.replace([' ', '_'], "-")
}

/// Port of `NormalizeModelID` (`catalog.go:183`).
pub fn normalize_model_id(value: String) -> Result<String, String> {
    let normalized = normalize_full_model_id(&value);
    let last = normalized.rsplit('/').next().unwrap_or(&normalized);
    Ok(last.replace([' ', '_'], "-"))
}

/// Port of `Lookup` (`catalog.go:150`): tries the full normalized ID first,
/// then the trailing segment; a candidate containing '/' can only match
/// namespaced patterns.
fn lookup_inner(model_id: &str) -> (bool, String, Option<&'static Capability>) {
    let normalized = normalize_model_id(model_id.to_string()).unwrap_or_default();
    if normalized.is_empty() {
        return (false, String::new(), None);
    }
    let full_id = normalize_full_model_id(model_id);
    for candidate in [&full_id, &normalized] {
        if candidate.is_empty() {
            continue;
        }
        for rule in CAPABILITY_RULES.iter() {
            if candidate.contains('/') && !rule.pattern_str.contains('/') {
                continue;
            }
            if rule.pattern.is_match(candidate) {
                return (true, normalized.clone(), Some(&rule.capability));
            }
        }
    }
    (false, normalized, None)
}

fn capability_json(c: &Capability) -> Value {
    json!({
        "DisplayName": c.display_name,
        "Source": c.source,
        "ContextWindowTokens": c.context_window_tokens,
        "MaxOutputTokens": c.max_output_tokens,
        "SupportsVision": c.supports_vision,
        "SupportsAudio": c.supports_audio,
        "SupportsTools": c.supports_tools,
        "SupportsThinking": c.supports_thinking,
        "ReasoningEfforts": c.reasoning_efforts,
        "Pricing": c.pricing.as_ref().map(|p| json!({
            "Input": p.input,
            "Output": p.output,
            "CacheRead": p.cache_read,
            "CacheWrite": p.cache_write,
            "Currency": p.currency,
            "Source": p.source,
        })),
    })
}

/// Port of `Lookup` (`catalog.go:150`).
pub fn lookup(model_id: String) -> Result<Value, String> {
    let (covered, normalized, cap) = lookup_inner(&model_id);
    Ok(json!({
        "Covered": covered,
        "NormalizedID": normalized,
        "Capability": cap.map(capability_json),
    }))
}

/// Port of `WindowTokens` (`catalog.go:206`).
pub fn window_tokens(model_id: String) -> Result<i64, String> {
    Ok(lookup_inner(&model_id)
        .2
        .map(|c| c.context_window_tokens)
        .unwrap_or(0))
}

/// Port of `MaxOutputTokens` (`catalog.go:216`).
pub fn max_output_tokens(model_id: String) -> Result<i64, String> {
    Ok(lookup_inner(&model_id)
        .2
        .map(|c| c.max_output_tokens)
        .unwrap_or(0))
}

/// Port of `BuiltinPricingCurrencyForAdapter` (`catalog.go:261`).
pub fn builtin_pricing_currency_for_adapter(
    supplier_id: String,
    provider: String,
    base_url: String,
) -> Result<String, String> {
    let _ = provider;
    let supplier = go_lower(supplier_id.trim());
    let base = go_lower(base_url.trim());
    if supplier == "minimax"
        || supplier == "minimax_en"
        || base.contains("minimaxi")
        || base.contains("minimax.io")
        || base.contains("minimax.com")
    {
        return Ok("CNY".to_string());
    }
    if supplier == "volcengine"
        || supplier == "volcengine_agent"
        || supplier == "doubaoseed"
        || supplier == "byteplus"
        || base.contains("volces.com")
        || base.contains("bytepluses.com")
    {
        return Ok("CNY".to_string());
    }
    Ok("USD".to_string())
}

/// Port of `Resolve` (`catalog.go:510`).
pub fn resolve(model_id: String, explicit_tokens: i64) -> Result<i64, String> {
    if explicit_tokens > 0 {
        return Ok(explicit_tokens);
    }
    window_tokens(model_id)
}

/// Port of `ResolveContextBudget` (`budget.go:26`): minimum of all known
/// positive limits; 200000 default when nothing is known.
pub fn resolve_context_budget(input: Value) -> Result<Value, String> {
    let get = |k: &str| input.get(k).and_then(Value::as_i64).unwrap_or(0);
    let model_id = input
        .get("ModelID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let capability = window_tokens(model_id.clone())?;
    let configured = get("ConfiguredTokens");
    let requested = get("RequestedTokens");
    let ceiling = get("CeilingTokens");
    let (mut effective, mut source) = (0i64, String::new());
    for (value, name) in [
        (capability, "capability"),
        (configured, "configured"),
        (requested, "requested"),
        (ceiling, "ceiling"),
    ] {
        if value > 0 && (effective == 0 || value < effective) {
            effective = value;
            source = name.to_string();
        }
    }
    if effective == 0 {
        effective = 200000;
        source = "default".to_string();
    }
    Ok(json!({
        "ModelID": model_id,
        "CapabilityTokens": capability,
        "ConfiguredTokens": configured,
        "RequestedTokens": requested,
        "CeilingTokens": ceiling,
        "EffectiveTokens": effective,
        "Source": source,
    }))
}

// ---------- thinking efforts ----------

const MAX_CUSTOM_THINKING_EFFORTS: usize = 8;

static CUSTOM_EFFORT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,31}$").unwrap());

/// Port of `IsStandardThinkingEffort` (`thinking_effort.go:17`).
pub fn is_standard_thinking_effort(value: String) -> Result<bool, String> {
    Ok(matches!(
        go_lower(value.trim()).as_str(),
        "disabled" | "low" | "medium" | "high" | "xhigh" | "max"
    ))
}

/// Port of `NormalizeCustomThinkingEffort` (`thinking_effort.go:28`).
pub fn normalize_custom_thinking_effort(value: String) -> Result<String, String> {
    let text = go_lower(value.trim());
    if text.is_empty() || is_standard_thinking_effort(text.clone())? {
        return Ok(String::new());
    }
    if !CUSTOM_EFFORT_RE.is_match(&text) {
        return Ok(String::new());
    }
    Ok(text)
}

/// Port of `NormalizeCustomThinkingEfforts` (`thinking_effort.go:41`):
/// validate, dedupe, cap at 8; nil when input is nil or all invalid.
/// `serde_json::Value` because a JSON `null` argument must reach the port
/// (Go nil slice → nil result), which `Option<Vec<T>>` already maps to.
pub fn normalize_custom_thinking_efforts(values: Option<Vec<String>>) -> Result<Value, String> {
    let Some(values) = values else {
        return Ok(Value::Null);
    };
    if values.is_empty() {
        return Ok(Value::Null);
    }
    let mut seen = std::collections::HashSet::new();
    let mut output = Vec::new();
    for value in values {
        let normalized = normalize_custom_thinking_effort(value)?;
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        output.push(normalized);
        if output.len() >= MAX_CUSTOM_THINKING_EFFORTS {
            break;
        }
    }
    if output.is_empty() {
        return Ok(Value::Null);
    }
    Ok(json!(output))
}

/// Port of `ContainsCustomThinkingEffort` (`thinking_effort.go:69`).
pub fn contains_custom_thinking_effort(values: Vec<String>, value: String) -> Result<bool, String> {
    let text = go_lower(value.trim());
    if text.is_empty() {
        return Ok(false);
    }
    Ok(values
        .iter()
        .any(|item| item.trim().eq_ignore_ascii_case(&text)))
}

/// Port of `FirstInvalidCustomThinkingEffort` (`thinking_effort.go:85`).
pub fn first_invalid_custom_thinking_effort(values: Vec<String>) -> Result<String, String> {
    for value in values {
        let text = value.trim();
        if text.is_empty() || is_standard_thinking_effort(text.to_string())? {
            continue;
        }
        if normalize_custom_thinking_effort(text.to_string())?.is_empty() {
            return Ok(value);
        }
    }
    Ok(String::new())
}

/// The standard effort `raw` means, including common aliases; empty if unknown.
pub fn normalize_standard_thinking_effort(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "disabled" | "disable" | "off" | "none" | "false" | "no" | "0" => "disabled",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "very_high" | "very-high" | "veryhigh" | "x-high" | "extra_high"
        | "extra-high" | "extrahigh" => "xhigh",
        "max" | "maximum" => "max",
        _ => "",
    }
}

fn thinking_effort_rank(value: &str) -> Option<usize> {
    ["disabled", "low", "medium", "high", "xhigh", "max"]
        .iter()
        .position(|known| *known == value)
}

/// Lowers `value` to `maximum` when both are standard efforts. Custom values are
/// only checked against their channel's allow list, so they pass through.
pub fn cap_thinking_effort<'a>(value: &'a str, maximum: &'a str) -> &'a str {
    match (thinking_effort_rank(value), thinking_effort_rank(maximum)) {
        (Some(current), Some(limit)) if current > limit => maximum,
        _ => value,
    }
}
