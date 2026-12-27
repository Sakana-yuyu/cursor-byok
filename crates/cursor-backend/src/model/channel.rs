//! Applies a configured channel to a request.

use cursor_core::{modelchannel, modelcontext};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::send;
use super::types::StreamRequest;

/// One configured way of reaching a model.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedChannel {
    pub id: String,
    pub name: String,
    pub group_name: String,
    pub provider: String,
    pub protocol_mode: String,
    pub protocol_group: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub context_window_tokens: i64,
    pub max_tokens: i64,
    pub reasoning_effort: String,
    pub custom_thinking_efforts: Vec<String>,
    pub openai_endpoint: String,
    pub openai_request_group: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params_json: String,
    pub custom_headers_enabled: bool,
    pub custom_headers_json: String,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params_json: String,
    pub anthropic_auth_mode: String,
    pub anthropic_max_tokens: i64,
    pub anthropic_thinking_effort: String,
    pub fast_mode: bool,
    pub openai_service_tier: String,
    pub tool_call_mode: String,
    pub thinking_budget_tokens: i64,
    /// Streams allowed at once on this key; zero means no limit.
    pub max_concurrency_per_key: usize,
}

// The key and the headers are secrets: never print them.
impl std::fmt::Debug for ResolvedChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedChannel")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl ResolvedChannel {
    /// Changes when anything about how the channel is reached changes, so that
    /// an edited channel starts with a clean record.
    pub fn fingerprint(&self) -> String {
        let number = |value: i64| value.to_string();
        let flag = |value: bool| value.to_string();
        let fields = [
            self.id.trim(),
            self.provider.trim(),
            self.protocol_mode.trim(),
            self.protocol_group.trim(),
            self.base_url.trim(),
            self.api_key.trim(),
            self.model.trim(),
            &number(self.context_window_tokens),
            &number(self.max_tokens),
            self.reasoning_effort.trim(),
            self.openai_endpoint.trim(),
            self.openai_request_group.trim(),
            &flag(self.openai_extra_params_enabled),
            self.openai_extra_params_json.trim(),
            &flag(self.custom_headers_enabled),
            self.custom_headers_json.trim(),
            &flag(self.anthropic_extra_params_enabled),
            self.anthropic_extra_params_json.trim(),
            self.anthropic_auth_mode.trim(),
            &number(self.anthropic_max_tokens),
            self.anthropic_thinking_effort.trim(),
            &flag(self.fast_mode),
            self.openai_service_tier.trim(),
            &number(self.thinking_budget_tokens),
            self.tool_call_mode.trim(),
        ];
        let mut hasher = Sha256::new();
        for field in fields {
            hasher.update(format!("{}:{field}\0", field.len()));
        }
        hex::encode(hasher.finalize())
    }
}

/// A request bound to one channel, ready to be sent.
#[derive(Debug, Clone)]
pub struct Bound {
    pub request: StreamRequest,
    pub channel: send::Channel,
    /// An OpenAI channel serving Claude, moved to the Anthropic protocol.
    pub upgraded: bool,
}

fn standard(effort: &str) -> &'static str {
    modelcontext::normalize_standard_thinking_effort(effort)
}

/// The efforts OpenAI takes; `disabled` is not one.
fn openai_effort(effort: &str) -> &'static str {
    match standard(effort) {
        "disabled" => "",
        effort => effort,
    }
}

fn is_custom(values: &[String], value: &str) -> bool {
    modelcontext::contains_custom_thinking_effort(values.to_vec(), value.to_string())
        .unwrap_or(false)
}

fn normalized_custom(value: &str) -> String {
    modelcontext::normalize_custom_thinking_effort(value.to_string()).unwrap_or_default()
}

/// The effort for this turn. The channel's standard effort is a ceiling; a
/// custom one, chosen at run time or configured, is passed through.
fn effective_effort(runtime: &str, maximum: &str, default: &str, custom: &[String]) -> String {
    let mut current = standard(runtime).to_string();
    let chosen_custom = current.is_empty() && is_custom(custom, runtime);
    if chosen_custom {
        current = runtime.trim().to_lowercase();
    }
    let maximum = standard(maximum);
    if maximum == "disabled" {
        return "disabled".into();
    }
    if current.is_empty() {
        let default = default.trim().to_lowercase();
        if !default.is_empty() && !normalized_custom(&default).is_empty() {
            return default;
        }
        return maximum.into();
    }
    if maximum.is_empty() || chosen_custom {
        return current;
    }
    modelcontext::cap_thinking_effort(&current, maximum).to_string()
}

/// Fills in what the channel decides. The messages are left as they are.
pub fn bind(request: &StreamRequest, channel: &ResolvedChannel) -> Bound {
    let trimmed = |value: &str| value.trim().to_string();
    let mut resolved = request.clone();
    let mut provider = trimmed(&channel.provider);
    let mut protocol_group = trimmed(&channel.protocol_group);
    resolved.base_url = trimmed(&channel.base_url);
    resolved.provider_model_id = trimmed(&channel.model);
    let window = modelcontext::resolve_context_budget(json!({
        "ModelID": channel.model,
        "ConfiguredTokens": channel.context_window_tokens,
        "RequestedTokens": request.requested_context_window_tokens,
        "CeilingTokens": request.context_window_tokens,
    }))
    .ok()
    .and_then(|budget| budget["EffectiveTokens"].as_i64())
    .unwrap_or(200_000);
    resolved.resolved_context_window_tokens = window;
    resolved.context_window_tokens = window;

    let configured = channel.reasoning_effort.as_str();
    let mut maximum = standard(configured).to_string();
    let mut default = String::new();
    if maximum.is_empty() && is_custom(&channel.custom_thinking_efforts, configured) {
        default = configured.trim().to_lowercase();
    }
    if provider == "anthropic" {
        maximum = standard(&channel.anthropic_thinking_effort).to_string();
        default.clear();
    }
    resolved.reasoning_effort = openai_effort(configured).to_string();
    if resolved.reasoning_effort.is_empty() {
        resolved.reasoning_effort.clone_from(&default);
    }
    resolved.tool_call_mode = trimmed(&channel.tool_call_mode);
    resolved.openai_request_group = trimmed(&channel.openai_request_group);
    resolved.openai_extra_params_enabled = channel.openai_extra_params_enabled;
    resolved.openai_extra_params_json = trimmed(&channel.openai_extra_params_json);
    resolved.fast_mode = channel.fast_mode;
    resolved.openai_service_tier = trimmed(&channel.openai_service_tier);
    resolved.anthropic_extra_params_enabled = channel.anthropic_extra_params_enabled;
    resolved.anthropic_extra_params_json = trimmed(&channel.anthropic_extra_params_json);
    resolved.anthropic_max_tokens = channel.anthropic_max_tokens;
    resolved.anthropic_thinking_effort = trimmed(&channel.anthropic_thinking_effort);

    let mut runtime = standard(&request.thinking_effort).to_string();
    if runtime.is_empty() && is_custom(&channel.custom_thinking_efforts, &request.thinking_effort) {
        runtime = request.thinking_effort.trim().to_lowercase();
    }
    let effective = effective_effort(
        &runtime,
        &maximum,
        &default,
        &channel.custom_thinking_efforts,
    );
    if effective == "disabled" {
        resolved.reasoning_effort.clear();
        resolved.anthropic_thinking_effort.clear();
    } else if !effective.is_empty() {
        resolved.reasoning_effort = openai_effort(&effective).to_string();
        if resolved.reasoning_effort.is_empty()
            && provider != "anthropic"
            && provider != "gemini"
            && !normalized_custom(&effective).is_empty()
        {
            resolved.reasoning_effort.clone_from(&effective);
        }
        resolved.anthropic_thinking_effort.clone_from(&effective);
    }
    resolved.thinking_effort = effective;

    if resolved.max_tokens <= 0 && channel.max_tokens > 0 {
        resolved.max_tokens = channel.max_tokens;
    }
    if request.max_tokens > 0
        && (resolved.anthropic_max_tokens <= 0
            || request.max_tokens < resolved.anthropic_max_tokens)
    {
        resolved.anthropic_max_tokens = request.max_tokens;
    }
    if resolved.anthropic_max_tokens <= 0 && resolved.max_tokens > 0 {
        resolved.anthropic_max_tokens = resolved.max_tokens;
    }
    if resolved.provider_model_id.is_empty() {
        resolved.provider_model_id = trimmed(&request.model_id);
    }

    // Claude's prefix cache needs the Anthropic protocol. `fixed` opts out.
    let mut openai_endpoint = trimmed(&channel.openai_endpoint);
    let upgraded = provider.eq_ignore_ascii_case("openai")
        && resolved
            .provider_model_id
            .to_lowercase()
            .starts_with("claude")
        && !channel.protocol_mode.trim().eq_ignore_ascii_case("fixed");
    if upgraded {
        provider = "anthropic".into();
        protocol_group = "messages".into();
        resolved.base_url =
            modelchannel::base_url_without_known_open_ai_endpoint(resolved.base_url.clone())
                .unwrap_or(resolved.base_url);
        if resolved.anthropic_thinking_effort.is_empty() {
            resolved.anthropic_thinking_effort = standard(&resolved.reasoning_effort).to_string();
        }
        openai_endpoint.clear();
        resolved.openai_request_group.clear();
    }
    resolved.provider = provider;
    Bound {
        channel: send::Channel {
            api_key: trimmed(&channel.api_key),
            custom_headers_enabled: channel.custom_headers_enabled,
            custom_headers_json: trimmed(&channel.custom_headers_json),
            anthropic_auth_mode: trimmed(&channel.anthropic_auth_mode),
            compatibility_kind: String::new(),
            openai_endpoint,
            protocol_mode: trimmed(&channel.protocol_mode),
            protocol_group,
        },
        request: resolved,
        upgraded,
    }
}

/// Goes back to the OpenAI protocol when a relay has no Messages endpoint.
pub fn downgrade(bound: &mut Bound, channel: &ResolvedChannel) {
    bound.upgraded = false;
    bound.request.provider = "openai".into();
    bound.request.openai_request_group = channel.openai_request_group.trim().into();
    bound.channel.protocol_group = match channel.protocol_group.trim() {
        "" => "chat_completions".into(),
        group => group.into(),
    };
    bound.channel.openai_endpoint = channel.openai_endpoint.trim().into();
}
