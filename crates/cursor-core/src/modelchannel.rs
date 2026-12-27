//! The Rust port of `internal/modelchannel/`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

use sha2::{Digest, Sha256};
use url::Url;

const CHANNEL_ID_HEX_LENGTH: usize = 16;

const OPENAI_ENDPOINT_RESPONSES: &str = "/v1/responses";
const OPENAI_ENDPOINT_CHAT_COMPLETIONS: &str = "/v1/chat/completions";
const OPENAI_ENDPOINT_CUSTOM: &str = "/custom";

const OPENAI_REQUEST_GROUP_RESPONSES: &str = "responses";
const OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS: &str = "chat_completions";
const OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS_COMPAT: &str = "chat_completions_compat";

const PROTOCOL_MODE_AUTO: &str = "auto";
const PROTOCOL_MODE_FIXED: &str = "fixed";

const PROTOCOL_GROUP_RESPONSES: &str = OPENAI_REQUEST_GROUP_RESPONSES;
const PROTOCOL_GROUP_CHAT_COMPLETIONS: &str = OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS;
const PROTOCOL_GROUP_CHAT_COMPLETIONS_COMPAT: &str = OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS_COMPAT;
const PROTOCOL_GROUP_ANTHROPIC_MESSAGES: &str = "messages";
const PROTOCOL_GROUP_GEMINI_NATIVE: &str = "gemini_native";

const ANTHROPIC_AUTH_MODE_LEGACY_DUAL: &str = "legacy_dual";
const ANTHROPIC_AUTH_MODE_AUTO: &str = "auto";
const ANTHROPIC_AUTH_MODE_API_KEY: &str = "x_api_key";
const ANTHROPIC_AUTH_MODE_BEARER: &str = "bearer";

// ---------- auth.go ----------

/// Port of `NormalizeAnthropicAuthMode` (`internal/modelchannel/auth.go:18`).
pub fn normalize_anthropic_auth_mode(value: String) -> Result<String, String> {
    let normalized = value.trim().to_lowercase();
    Ok(match normalized.as_str() {
        "" => ANTHROPIC_AUTH_MODE_LEGACY_DUAL.to_string(),
        ANTHROPIC_AUTH_MODE_LEGACY_DUAL
        | ANTHROPIC_AUTH_MODE_AUTO
        | ANTHROPIC_AUTH_MODE_API_KEY
        | ANTHROPIC_AUTH_MODE_BEARER => normalized,
        _ => String::new(),
    })
}

/// Port of `AnthropicAuthToken` (`internal/modelchannel/auth.go:29`).
pub fn anthropic_auth_token(value: String) -> Result<String, String> {
    let token = value.trim();
    // Go checks EqualFold on the byte prefix; ASCII-only comparison is byte-safe
    // even when the rest of the string is multi-byte UTF-8.
    if token.len() >= "Bearer ".len()
        && token.as_bytes()[.."Bearer ".len()].eq_ignore_ascii_case(b"Bearer ")
    {
        return Ok(token["Bearer ".len()..].trim().to_string());
    }
    Ok(token.to_string())
}

// ---------- identity.go ----------

// Go's url.Parse accepts relative references (empty scheme/host are legal);
// Rust's Url::parse requires an absolute URL. To keep the same error cascade —
// only "not a URL" strings reach the syntax error — do a lenient pre-check:
// anything Url::parse fails but contains no forbidden chars is treated as
// having an empty scheme so the downstream "http or https" branch fires.
// go_url_parse approximates Go's url.Parse: accepts relative references
// (empty scheme/host legal), errors on control bytes, and when a ':' appears
// before any '/', '?' or '#' requires the prefix to be a valid scheme
// ([a-zA-Z][a-zA-Z0-9+-.]*). Rust's Url::parse is stricter — it requires an
// absolute scheme — so relative refs get wrapped with a dummy scheme just to
// satisfy Url, then downstream code sees the same empty-scheme semantics as Go.
fn go_url_parse(raw: &str) -> Result<Url, String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid".to_string());
    }
    if let Ok(u) = Url::parse(raw) {
        return Ok(u);
    }
    // Go's own failure conditions for inputs Url::parse rejects:
    //   - leading ':'
    //   - a ':' before '/', '?', '#' whose prefix isn't a valid scheme
    let first_special = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    if let Some(colon) = raw[..first_special].find(':') {
        let prefix = &raw[..colon];
        let valid_scheme = !prefix.is_empty()
            && prefix
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid_scheme {
            return Err("invalid".to_string());
        }
    }
    Url::parse(&format!("relative:{raw}")).map_err(|_| "invalid".to_string())
}

/// Port of `NormalizeBaseURL` (`internal/modelchannel/identity.go:23`).
pub fn normalize_base_url(raw: String) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("模型适配器 baseURL 不能为空".to_string());
    }
    let parsed =
        go_url_parse(trimmed).map_err(|_| "模型适配器 baseURL 不是合法 URL".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("模型适配器 baseURL 仅支持 http 或 https".to_string());
    }
    if parsed.host_str().unwrap_or("").trim().is_empty() {
        return Err("模型适配器 baseURL 缺少主机名".to_string());
    }
    let normalized = parsed.as_str().trim_end_matches('/').to_string();
    if normalized.is_empty() {
        return Ok(parsed.as_str().to_string());
    }
    Ok(normalized)
}

/// Port of `NormalizeOpenAIEndpoint` (`internal/modelchannel/identity.go:50`).
pub fn normalize_open_ai_endpoint(
    provider_type: String,
    endpoint: String,
) -> Result<String, String> {
    if provider_type.trim().to_lowercase() != "openai" {
        return Ok(String::new());
    }
    let normalized = endpoint.trim();
    Ok(match normalized {
        "" => OPENAI_ENDPOINT_RESPONSES.to_string(),
        OPENAI_ENDPOINT_RESPONSES | OPENAI_ENDPOINT_CHAT_COMPLETIONS | OPENAI_ENDPOINT_CUSTOM => {
            normalized.to_string()
        }
        _ => String::new(),
    })
}

/// Port of `NormalizeOpenAIRequestGroup` (`internal/modelchannel/identity.go:65`).
pub fn normalize_open_ai_request_group(
    provider_type: String,
    endpoint: String,
    group: String,
) -> Result<String, String> {
    if provider_type.trim().to_lowercase() != "openai" {
        return Ok(String::new());
    }
    let normalized = group.trim();
    Ok(match normalized {
        "" => {
            if open_ai_endpoint_shape(endpoint)? == OPENAI_REQUEST_GROUP_RESPONSES {
                OPENAI_REQUEST_GROUP_RESPONSES.to_string()
            } else {
                OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS.to_string()
            }
        }
        OPENAI_REQUEST_GROUP_RESPONSES
        | OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS
        | OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS_COMPAT => normalized.to_string(),
        _ => String::new(),
    })
}

/// Port of `OpenAIRequestGroupSupportsAdvancedFields` (`internal/modelchannel/identity.go:85`).
pub fn open_ai_request_group_supports_advanced_fields(group: String) -> Result<bool, String> {
    Ok(group.trim() != OPENAI_REQUEST_GROUP_CHAT_COMPLETIONS_COMPAT)
}

/// Port of `OpenAIEndpointShape` (`internal/modelchannel/identity.go:92`).
pub fn open_ai_endpoint_shape(endpoint: String) -> Result<String, String> {
    let lower = endpoint.trim().to_lowercase();
    if lower.ends_with("/responses") {
        Ok(OPENAI_REQUEST_GROUP_RESPONSES.to_string())
    } else {
        Ok("chat/completions".to_string())
    }
}

fn build_channel_id_inner(parts: &[&str]) -> String {
    let payload = parts.join("\n");
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())[..CHANNEL_ID_HEX_LENGTH].to_string()
}

/// Port of `BuildLegacyChannelID` (`internal/modelchannel/identity.go:104`).
pub fn build_legacy_channel_id(
    base_url: String,
    model_id: String,
    api_key: String,
    name: String,
) -> Result<String, String> {
    Ok(build_channel_id_inner(&[
        base_url.trim(),
        model_id.trim(),
        api_key.trim(),
        name.trim(),
    ]))
}

/// Port of `BuildChannelID` (`internal/modelchannel/identity.go:113`).
pub fn build_channel_id(
    base_url: String,
    model_id: String,
    api_key: String,
    name: String,
    open_ai_endpoint: String,
) -> Result<String, String> {
    let _ = name.trim(); // presentation-only, intentionally unused
    let endpoint = open_ai_endpoint.trim();
    if endpoint.is_empty() {
        return Ok(build_channel_id_inner(&[
            base_url.trim(),
            model_id.trim(),
            api_key.trim(),
        ]));
    }
    Ok(build_channel_id_inner(&[
        base_url.trim(),
        model_id.trim(),
        api_key.trim(),
        endpoint,
    ]))
}

/// Port of `BuildSourcedChannelID` (`internal/modelchannel/identity.go:135`).
pub fn build_sourced_channel_id(
    source: String,
    base_url: String,
    model_id: String,
    api_key: String,
    name: String,
    open_ai_endpoint: String,
) -> Result<String, String> {
    let _ = name.trim(); // presentation-only
    Ok(build_channel_id_inner(&[
        source.trim(),
        base_url.trim(),
        model_id.trim(),
        api_key.trim(),
        open_ai_endpoint.trim(),
    ]))
}

// ---------- protocol.go ----------

/// Port of `NormalizeProtocolMode` (`internal/modelchannel/protocol.go:18`).
pub fn normalize_protocol_mode(value: String) -> Result<String, String> {
    Ok(match value.trim().to_lowercase().as_str() {
        "" | PROTOCOL_MODE_AUTO => PROTOCOL_MODE_AUTO.to_string(),
        PROTOCOL_MODE_FIXED => PROTOCOL_MODE_FIXED.to_string(),
        _ => String::new(),
    })
}

/// Port of `NormalizeProtocolGroup` (`internal/modelchannel/protocol.go:28`).
pub fn normalize_protocol_group(provider_type: String, value: String) -> Result<String, String> {
    let provider = provider_type.trim().to_lowercase();
    let group = value.trim().to_lowercase();
    Ok(match provider.as_str() {
        "openai" => match group.as_str() {
            PROTOCOL_GROUP_RESPONSES
            | PROTOCOL_GROUP_CHAT_COMPLETIONS
            | PROTOCOL_GROUP_CHAT_COMPLETIONS_COMPAT => group,
            _ => String::new(),
        },
        "anthropic" => {
            if group.is_empty() || group == PROTOCOL_GROUP_ANTHROPIC_MESSAGES {
                PROTOCOL_GROUP_ANTHROPIC_MESSAGES.to_string()
            } else {
                String::new()
            }
        }
        "gemini" => {
            if group.is_empty() || group == PROTOCOL_GROUP_GEMINI_NATIVE {
                PROTOCOL_GROUP_GEMINI_NATIVE.to_string()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    })
}

/// Port of `ClassifyProtocolGroup` (`internal/modelchannel/protocol.go:50`).
pub fn classify_protocol_group(
    provider_type: String,
    model_id: String,
    base_url: String,
    endpoint: String,
    configured_group: String,
) -> Result<String, String> {
    let provider = provider_type.trim().to_lowercase();
    if provider == "anthropic" {
        return Ok(PROTOCOL_GROUP_ANTHROPIC_MESSAGES.to_string());
    }
    if provider == "gemini" {
        return Ok(PROTOCOL_GROUP_GEMINI_NATIVE.to_string());
    }
    if provider != "openai" {
        return Ok(String::new());
    }
    let configured = normalize_protocol_group(provider_type.clone(), configured_group)?;
    if !configured.is_empty() {
        return Ok(configured);
    }
    let endpoint_lower = url_path_for_protocol(endpoint)?.to_lowercase();
    let base_lower = url_path_for_protocol(base_url.clone())?.to_lowercase();
    let base_host = url_host_for_protocol(base_url)?;
    let model = model_id.trim().to_lowercase();
    if base_lower.ends_with("/responses") {
        return Ok(PROTOCOL_GROUP_RESPONSES.to_string());
    }
    if base_lower.ends_with("/chat/completions") {
        return Ok(PROTOCOL_GROUP_CHAT_COMPLETIONS.to_string());
    }
    if base_host == "api.openai.com"
        || model.starts_with("gpt-")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
    {
        return Ok(PROTOCOL_GROUP_RESPONSES.to_string());
    }
    if !model.is_empty() {
        return Ok(PROTOCOL_GROUP_CHAT_COMPLETIONS.to_string());
    }
    if endpoint_lower.ends_with("/responses") {
        return Ok(PROTOCOL_GROUP_RESPONSES.to_string());
    }
    Ok(PROTOCOL_GROUP_CHAT_COMPLETIONS.to_string())
}

/// Port of `ResolveProtocolGroup` (`internal/modelchannel/protocol.go:88`).
pub fn resolve_protocol_group(
    mode: String,
    provider_type: String,
    model_id: String,
    base_url: String,
    endpoint: String,
    configured_group: String,
) -> Result<String, String> {
    let normalized_mode = normalize_protocol_mode(mode)?;
    if normalized_mode.is_empty() {
        return Ok(String::new());
    }
    if normalized_mode == PROTOCOL_MODE_FIXED {
        return normalize_protocol_group(provider_type, configured_group);
    }
    classify_protocol_group(
        provider_type,
        model_id,
        base_url,
        endpoint,
        configured_group,
    )
}

/// Port of `OpenAIEndpointForProtocolGroup` (`internal/modelchannel/protocol.go:100`).
pub fn open_ai_endpoint_for_protocol_group(
    group: String,
    current_endpoint: String,
) -> Result<String, String> {
    if current_endpoint.trim() == OPENAI_ENDPOINT_CUSTOM {
        return Ok(OPENAI_ENDPOINT_CUSTOM.to_string());
    }
    Ok(
        match normalize_protocol_group("openai".to_string(), group)?.as_str() {
            PROTOCOL_GROUP_RESPONSES => OPENAI_ENDPOINT_RESPONSES.to_string(),
            PROTOCOL_GROUP_CHAT_COMPLETIONS | PROTOCOL_GROUP_CHAT_COMPLETIONS_COMPAT => {
                OPENAI_ENDPOINT_CHAT_COMPLETIONS.to_string()
            }
            _ => String::new(),
        },
    )
}

/// Port of `InferProviderType` (`internal/modelchannel/protocol.go:120`).
pub fn infer_provider_type(model_id: String, fallback: String) -> Result<String, String> {
    let model = model_id.trim().to_lowercase();
    if model.starts_with("claude") {
        return Ok("anthropic".to_string());
    }
    if model.starts_with("gemini") {
        return Ok("gemini".to_string());
    }
    let fallback = fallback.trim().to_lowercase();
    if fallback == "anthropic" || fallback == "gemini" || fallback == "openai" {
        return Ok(fallback);
    }
    Ok("openai".to_string())
}

/// Port of `IsMetaModelAlias` (`internal/modelchannel/resolve.go:6`).
pub fn is_meta_model_alias(model_ref: String) -> Result<bool, String> {
    Ok(matches!(
        model_ref.trim().to_lowercase().as_str(),
        "fast" | "default" | "auto"
    ))
}

// ---------- transport.go ----------

fn clean_transport_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    if !path.starts_with('/') {
        return format!("/{path}");
    }
    path.to_string()
}

fn parse_transport_url(raw: &str) -> Result<Url, String> {
    let parsed = go_url_parse(raw.trim()).map_err(|_| "transport URL is invalid".to_string())?;
    let scheme = parsed.scheme().trim().to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("transport URL must use http or https".to_string());
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err("transport URL host is required".to_string());
    }
    let mut parsed = parsed;
    parsed.set_fragment(None);
    Ok(parsed)
}

fn path_has_version_suffix(path: &str) -> bool {
    let path = path.trim().trim_end_matches('/');
    let index = path.rfind('/').map(|i| i + 1).unwrap_or(0);
    let segment = &path[index..];
    if segment.len() < 2 || !matches!(segment.as_bytes()[0], b'v' | b'V') {
        return false;
    }
    segment[1..].chars().all(|c| c.is_ascii_digit())
}

fn apply_open_ai_transport_path(parsed: &mut Url, group: &str) {
    let path = parsed.path().trim_end_matches('/').to_string();
    let lower = path.to_lowercase();
    let (target_suffix, default_path) = if group == PROTOCOL_GROUP_RESPONSES {
        ("/responses", OPENAI_ENDPOINT_RESPONSES)
    } else {
        ("/chat/completions", OPENAI_ENDPOINT_CHAT_COMPLETIONS)
    };
    if lower.ends_with(target_suffix) {
        return;
    }
    let new_path = if lower.ends_with("/chat/completions") {
        format!(
            "{}{}",
            &path[..path.len() - "/chat/completions".len()],
            target_suffix
        )
    } else if lower.ends_with("/responses") {
        format!(
            "{}{}",
            &path[..path.len() - "/responses".len()],
            target_suffix
        )
    } else if path_has_version_suffix(&path) {
        format!("{path}{target_suffix}")
    } else {
        format!("{path}{default_path}")
    };
    parsed.set_path(&clean_transport_path(&new_path));
}

fn apply_anthropic_transport_path(parsed: &mut Url) {
    let path = parsed.path().trim_end_matches('/').to_string();
    if path.to_lowercase().ends_with("/messages") {
        return;
    }
    let new_path = if path_has_version_suffix(&path) {
        format!("{path}/messages")
    } else {
        format!("{path}/v1/messages")
    };
    parsed.set_path(&clean_transport_path(&new_path));
}

fn gemini_url_has_complete_method(path: &str) -> bool {
    let lower = path.trim().to_lowercase();
    lower.ends_with(":generatecontent") || lower.ends_with(":streamgeneratecontent")
}

fn apply_gemini_transport_path(parsed: &mut Url, model_id: &str, stream: bool) {
    let method = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let base = parsed.path().trim_end_matches('/');
    let escaped = urlencoding::encode(model_id.trim());
    let raw_path = format!("{base}/models/{escaped}:{method}");
    let decoded = urlencoding::decode(&raw_path)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| raw_path.clone());
    parsed.set_path(&clean_transport_path(&decoded));
}

fn gemini_ensure_stream_method(parsed: &mut Url) {
    let trimmed = parsed.path().trim_end_matches('/').to_string();
    let lower = trimmed.to_lowercase();
    if !lower.ends_with(":generatecontent") {
        return;
    }
    let cut = trimmed.len() - ":generatecontent".len();
    parsed.set_path(&clean_transport_path(&format!(
        "{}:streamGenerateContent",
        &trimmed[..cut]
    )));
}

fn set_raw_query_value(parsed: &mut Url, key: &str, value: &str) {
    let encoded_key = urlencoding::encode(key);
    let encoded_value = urlencoding::encode(value);
    let mut output: Vec<String> = Vec::new();
    let mut replaced = false;
    for part in parsed.query().unwrap_or("").split('&') {
        if part.is_empty() {
            continue;
        }
        let name = part.split('=').next().unwrap_or("");
        let decoded = urlencoding::decode(name)
            .map(|c| c.into_owned())
            .unwrap_or_default();
        if decoded == key {
            if !replaced {
                output.push(format!("{encoded_key}={encoded_value}"));
                replaced = true;
            }
            continue;
        }
        output.push(part.to_string());
    }
    if !replaced {
        output.push(format!("{encoded_key}={encoded_value}"));
    }
    parsed.set_query(Some(&output.join("&")));
}

/// Port of `ResolveTransportPlan` (`internal/modelchannel/transport.go:26`).
pub fn resolve_transport_plan(input: serde_json::Value) -> Result<serde_json::Value, String> {
    let get = |k: &str| {
        input
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let provider = get("Provider").trim().to_lowercase();
    let base_url = get("BaseURL");
    let model_id = get("ModelID");
    let protocol_mode = get("ProtocolMode");
    let protocol_group = get("ProtocolGroup");
    let open_ai_endpoint = get("OpenAIEndpoint");
    let stream = input
        .get("Stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut parsed = parse_transport_url(&base_url)?;
    let mut plan = serde_json::json!({
        "Provider": provider,
        "RequestURL": "",
        "ProtocolGroup": "",
        "OpenAIEndpoint": "",
    });
    match provider.as_str() {
        "openai" => {
            let group = resolve_protocol_group(
                protocol_mode,
                provider.clone(),
                model_id.clone(),
                base_url.clone(),
                open_ai_endpoint.clone(),
                protocol_group.clone(),
            )?;
            if group.is_empty() {
                return Err("openai protocol group is invalid".to_string());
            }
            let endpoint =
                open_ai_endpoint_for_protocol_group(group.clone(), open_ai_endpoint.clone())?;
            if endpoint.is_empty() {
                return Err("openai endpoint is invalid".to_string());
            }
            plan["ProtocolGroup"] = serde_json::json!(group);
            plan["OpenAIEndpoint"] = serde_json::json!(endpoint);
            if endpoint != OPENAI_ENDPOINT_CUSTOM {
                apply_open_ai_transport_path(&mut parsed, &group);
            }
        }
        "anthropic" => {
            plan["ProtocolGroup"] = serde_json::json!(PROTOCOL_GROUP_ANTHROPIC_MESSAGES);
            apply_anthropic_transport_path(&mut parsed);
        }
        "gemini" => {
            plan["ProtocolGroup"] = serde_json::json!(PROTOCOL_GROUP_GEMINI_NATIVE);
            if !gemini_url_has_complete_method(parsed.path()) {
                if model_id.trim().is_empty() {
                    return Err("gemini model id is required".to_string());
                }
                apply_gemini_transport_path(&mut parsed, &model_id, stream);
            } else if stream {
                gemini_ensure_stream_method(&mut parsed);
            }
            if stream {
                set_raw_query_value(&mut parsed, "alt", "sse");
            }
        }
        _ => {
            return Err(format!("unsupported provider {provider:?}"));
        }
    }
    plan["RequestURL"] = serde_json::json!(parsed.as_str());
    Ok(plan)
}

/// Port of `BaseURLWithoutKnownOpenAIEndpoint` (`internal/modelchannel/transport.go:71`).
pub fn base_url_without_known_open_ai_endpoint(raw: String) -> Result<String, String> {
    let parsed = match parse_transport_url(&raw) {
        Ok(p) => p,
        Err(_) => return Ok(raw.trim().to_string()),
    };
    let path = parsed.path().trim_end_matches('/').to_string();
    let lower = path.to_lowercase();
    let new_path = if lower.ends_with("/chat/completions") {
        path[..path.len() - "/chat/completions".len()].to_string()
    } else if lower.ends_with("/responses") {
        path[..path.len() - "/responses".len()].to_string()
    } else {
        path
    };
    let mut parsed = parsed;
    parsed.set_path(&clean_transport_path(&new_path));
    Ok(parsed.as_str().to_string())
}

/// Port of `SameEffectiveOrigin` (`internal/modelchannel/transport.go:89`).
pub fn same_effective_origin(left: String, right: String) -> Result<bool, String> {
    let left_url = match parse_transport_url(&left) {
        Ok(u) => u,
        Err(_) => return Ok(false),
    };
    let right_url = match parse_transport_url(&right) {
        Ok(u) => u,
        Err(_) => return Ok(false),
    };
    let effective_port = |u: &Url| -> String {
        u.port().map(|p| p.to_string()).unwrap_or_else(|| {
            if u.scheme().eq_ignore_ascii_case("https") {
                "443".to_string()
            } else {
                "80".to_string()
            }
        })
    };
    Ok(left_url.scheme().eq_ignore_ascii_case(right_url.scheme())
        && left_url
            .host_str()
            .unwrap_or("")
            .eq_ignore_ascii_case(right_url.host_str().unwrap_or(""))
        && effective_port(&left_url) == effective_port(&right_url))
}

/// Port of `URLPathForProtocol` (`internal/modelchannel/transport.go:99`).
pub fn url_path_for_protocol(raw: String) -> Result<String, String> {
    let trimmed = raw.trim();
    match go_url_parse(trimmed) {
        Err(_) => Ok(trimmed.to_string()),
        Ok(p) => {
            // Go: real scheme + opaque → Path is "". No scheme (relative ref,
            // wrapped as scheme "relative") → Path is the raw input unchanged
            // (Go does not percent-encode it).
            if p.scheme() == "relative" {
                // Relative ref: Go's Path is the percent-decoded path component.
                let decoded = urlencoding::decode(p.path())
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| p.path().to_string());
                return Ok(decoded);
            }
            if p.cannot_be_a_base() {
                return Ok(String::new());
            }
            Ok(p.path().to_string())
        }
    }
}

/// Port of `URLHostForProtocol` (`internal/modelchannel/transport.go:108`).
pub fn url_host_for_protocol(raw: String) -> Result<String, String> {
    match Url::parse(raw.trim()) {
        Ok(p) => Ok(p.host_str().unwrap_or("").trim().to_lowercase()),
        Err(_) => Ok(String::new()),
    }
}
