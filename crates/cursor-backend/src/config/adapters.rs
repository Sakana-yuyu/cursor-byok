//! Model adapter normalization and deduplication.

use std::collections::HashMap;

use cursor_core::{modelchannel, modelcontext, runtime};
use serde_json::{Map, Value};

use super::{ConfigError, ModelAdapterConfig, lower};

const CURSOR_ACCOUNT: &str = "cursor_account";

/// The core ports return `Result` only to mirror their bridge signature; the
/// functions used here cannot fail.
fn infallible(result: Result<String, String>) -> String {
    result.unwrap_or_default()
}

fn invalid(key: &'static str, message: impl Into<String>) -> ConfigError {
    ConfigError::keyed(key, message)
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

fn context_window(model_id: &str, configured: i64) -> i64 {
    modelcontext::resolve(model_id.to_string(), non_negative(configured)).unwrap_or_default()
}

fn custom_efforts(values: &[String]) -> Vec<String> {
    modelcontext::normalize_custom_thinking_efforts(Some(values.to_vec()))
        .ok()
        .and_then(|value| serde_json::from_value::<Option<Vec<String>>>(value).ok())
        .flatten()
        .unwrap_or_default()
}

fn reasoning_effort(value: &str, custom: &[String]) -> String {
    let is_custom =
        modelcontext::contains_custom_thinking_effort(custom.to_vec(), value.to_string())
            .unwrap_or_default();
    let text = lower(value);
    if is_custom {
        return text;
    }
    match text.as_str() {
        "" => "medium".into(),
        "low" | "medium" | "high" | "xhigh" | "max" => text,
        _ => String::new(),
    }
}

fn anthropic_thinking_effort(value: &str) -> String {
    let text = lower(value);
    match text.as_str() {
        "" => "xhigh".into(),
        "low" | "medium" | "high" | "xhigh" | "max" => text,
        _ => String::new(),
    }
}

/// Spare keys, trimmed, without blanks, repeats or the primary key.
fn api_key_pool(values: &[String], primary: &str) -> Vec<String> {
    let mut pool = Vec::<String>::new();
    for value in values {
        let value = value.trim();
        if !value.is_empty() && value != primary && !pool.iter().any(|key| key == value) {
            pool.push(value.to_string());
        }
    }
    pool
}

/// The persisted channel ID without the group and auth suffixes.
fn channel_identity(adapter: &ModelAdapterConfig) -> String {
    let channel = infallible(modelchannel::build_sourced_channel_id(
        adapter.source.clone(),
        adapter.base_url.clone(),
        adapter.model_id.clone(),
        adapter.api_key.clone(),
        adapter.display_name.clone(),
        adapter.open_ai_endpoint.clone(),
    ));
    format!("{channel}\n{}", adapter.group_name.trim())
}

fn stable_id(adapter: &ModelAdapterConfig) -> String {
    let id = channel_identity(adapter);
    let mode = infallible(modelchannel::normalize_anthropic_auth_mode(
        adapter.anthropic_auth_mode.clone(),
    ));
    if mode.is_empty() || mode == "legacy_dual" {
        id
    } else {
        format!("{id}-auth-{mode}")
    }
}

/// Spare keys and the other connection settings distinguish channels here but
/// stay out of the stable ID, so editing them does not move test records.
fn dedupe_identity(adapter: &ModelAdapterConfig) -> String {
    [
        stable_id(adapter).as_str(),
        adapter.group_name.trim(),
        adapter.protocol_mode.trim(),
        adapter.protocol_group.trim(),
        adapter.open_ai_request_group.trim(),
        adapter.anthropic_auth_mode.trim(),
        &adapter.custom_headers_enabled.to_string(),
        adapter.tool_call_mode.trim(),
        &adapter.max_concurrency_per_key.to_string(),
        adapter.compatibility_kind.trim(),
        adapter.custom_headers_json.trim(),
        &adapter.api_keys.join("\u{1f}"),
    ]
    .join("\n")
}

fn json_object(value: &str, field: &str) -> Result<Map<String, Value>, ConfigError> {
    const KEY: &str = "error.model_adapter.json_required";
    let text = value.trim();
    if text.is_empty() {
        return Err(invalid(KEY, format!("模型适配器 {field} 不能为空")));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(Value::Null) => Err(invalid(KEY, format!("模型适配器 {field} 必须是 JSON 对象"))),
        _ => Err(invalid(
            KEY,
            format!("模型适配器 {field} 必须是合法 JSON 对象"),
        )),
    }
}

fn validate_headers(value: &str) -> Result<(), ConfigError> {
    const KEY: &str = "error.model_adapter.headers_invalid";
    let headers = json_object(value, "customHeadersJSON")?;
    if headers.values().any(|v| !v.is_string() && !v.is_null()) {
        return Err(invalid(
            KEY,
            "模型适配器 customHeadersJSON 的值必须是字符串",
        ));
    }
    if headers.keys().any(|key| key.trim().is_empty()) {
        return Err(invalid(
            KEY,
            "模型适配器 customHeadersJSON 的请求头名称不能为空",
        ));
    }
    Ok(())
}

/// Bookkeeping shared by both adapter sources.
#[derive(Default)]
struct Channels {
    adapters: Vec<ModelAdapterConfig>,
    index_by_identity: HashMap<String, usize>,
    identity_by_id: HashMap<String, String>,
    explicit_id_by_identity: HashMap<String, String>,
}

impl Channels {
    /// Adds `next`, or folds it into the channel with the same identity and
    /// returns that channel's index.
    fn insert(
        &mut self,
        mut next: ModelAdapterConfig,
        identity: String,
        explicit_id: &str,
        fallback_id: String,
    ) -> Result<Option<(usize, ModelAdapterConfig)>, ConfigError> {
        next.id = if explicit_id.is_empty() {
            fallback_id
        } else {
            explicit_id.to_string()
        };
        if self
            .identity_by_id
            .get(&next.id)
            .is_some_and(|owner| *owner != identity)
        {
            return Err(invalid(
                "error.model_adapter.id_duplicate",
                "模型适配器 id 不能被不同模型配置重复使用",
            ));
        }
        let Some(&index) = self.index_by_identity.get(&identity) else {
            self.index_by_identity
                .insert(identity.clone(), self.adapters.len());
            self.identity_by_id
                .insert(next.id.clone(), identity.clone());
            if !explicit_id.is_empty() {
                self.explicit_id_by_identity
                    .insert(identity, explicit_id.to_string());
            }
            self.adapters.push(next);
            return Ok(None);
        };
        if !explicit_id.is_empty() {
            if self
                .explicit_id_by_identity
                .get(&identity)
                .is_some_and(|previous| previous != explicit_id)
            {
                return Err(invalid(
                    "error.model_adapter.id_conflict",
                    "相同模型连接不能配置不同的持久化 id",
                ));
            }
            let existing = &mut self.adapters[index];
            if existing.id != explicit_id {
                self.identity_by_id.remove(&existing.id);
                existing.id = explicit_id.to_string();
                self.identity_by_id
                    .insert(explicit_id.to_string(), identity.clone());
                self.explicit_id_by_identity
                    .insert(identity, explicit_id.to_string());
            }
        }
        Ok(Some((index, next)))
    }
}

/// Fills blanks of an existing channel from a duplicate of it.
fn fill_blanks(existing: &mut ModelAdapterConfig, next: ModelAdapterConfig) {
    macro_rules! fill {
        ($($field:ident),*) => {$(
            if existing.$field.is_empty() {
                existing.$field = next.$field;
            }
        )*};
    }
    fill!(
        group_name,
        tooltip_data,
        model_catalog_url,
        supplier_id,
        balance_query_url,
        balance_query_field,
        balance_query_headers,
        balance_profile,
        balance_access_token,
        balance_user_id,
        balance_coding_plan_provider,
        compatibility_kind,
        api_keys
    );
    if existing.context_window_tokens <= 0 {
        existing.context_window_tokens = next.context_window_tokens;
    }
    if existing.pricing.is_none() {
        existing.pricing = next.pricing;
    }
}

fn cursor_account_adapter(
    item: &ModelAdapterConfig,
    source: String,
    credential_scope: String,
) -> Result<ModelAdapterConfig, ConfigError> {
    if !item.base_url.trim().is_empty()
        || !item.api_key.trim().is_empty()
        || item.custom_headers_enabled
        || !item.custom_headers_json.trim().is_empty()
    {
        return Err(invalid(
            "error.model_adapter.cursor_account_credentials",
            "Cursor 账户模型不能配置第三方接口地址、API Key 或自定义请求头",
        ));
    }
    let mut next = ModelAdapterConfig {
        source,
        credential_scope,
        display_name: item.display_name.trim().into(),
        group_name: item.group_name.trim().into(),
        kind: CURSOR_ACCOUNT.into(),
        tooltip_data: item.tooltip_data.trim().into(),
        model_id: item.model_id.trim().into(),
        context_window_tokens: context_window(&item.model_id, item.context_window_tokens),
        max_completion_tokens: non_negative(item.max_completion_tokens),
        pricing: item.pricing.clone(),
        ..Default::default()
    };
    if next.tooltip_data.is_empty() {
        next.tooltip_data = "Cursor 账户模型".into();
    }
    if next.display_name.is_empty() || next.model_id.is_empty() {
        return Err(invalid(
            "error.model_adapter.cursor_account_identity",
            "Cursor 账户模型 displayName 和 modelID 不能为空",
        ));
    }
    Ok(next)
}

fn third_party_adapter(
    item: &ModelAdapterConfig,
    source: String,
    credential_scope: String,
) -> Result<ModelAdapterConfig, ConfigError> {
    let base_url =
        modelchannel::normalize_base_url(item.base_url.clone()).map_err(ConfigError::new)?;
    let kind = match lower(&item.kind).as_str() {
        kind @ ("openai" | "anthropic" | "gemini") => kind.to_string(),
        _ => String::new(),
    };
    let openai = kind == "openai";
    // Only OpenAI-compatible channels forward custom efforts verbatim.
    let custom = if openai {
        let bad = modelcontext::first_invalid_custom_thinking_effort(
            item.custom_thinking_efforts.clone(),
        )
        .unwrap_or_default();
        if !bad.is_empty() {
            return Err(invalid(
                "error.model_adapter.custom_thinking_efforts_invalid",
                format!(
                    "模型适配器自定义思考档位 {bad:?} 非法：仅支持字母数字开头、可含 - 与 _ 的 1~32 位标识符，且不能与标准档位同名"
                ),
            ));
        }
        custom_efforts(&item.custom_thinking_efforts)
    } else {
        Vec::new()
    };
    let protocol_mode = infallible(modelchannel::normalize_protocol_mode(
        item.protocol_mode.clone(),
    ));
    let configured_group = [&item.protocol_group, &item.open_ai_request_group]
        .iter()
        .map(|group| group.trim())
        .find(|group| !group.is_empty())
        .unwrap_or_default();
    let protocol_group = infallible(modelchannel::resolve_protocol_group(
        protocol_mode.clone(),
        kind.clone(),
        item.model_id.clone(),
        base_url.clone(),
        item.open_ai_endpoint.clone(),
        configured_group.to_string(),
    ));
    let mut endpoint = infallible(modelchannel::normalize_open_ai_endpoint(
        kind.clone(),
        item.open_ai_endpoint.clone(),
    ));
    if openai && endpoint != "/custom" {
        endpoint = infallible(modelchannel::open_ai_endpoint_for_protocol_group(
            protocol_group.clone(),
            endpoint,
        ));
    }
    let api_key = item.api_key.trim().to_string();
    let mut next = ModelAdapterConfig {
        id: String::new(),
        source,
        credential_scope,
        display_name: item.display_name.trim().into(),
        group_name: item.group_name.trim().into(),
        supplier_id: item.supplier_id.trim().into(),
        protocol_mode,
        base_url,
        api_keys: api_key_pool(&item.api_keys, &api_key),
        api_key,
        tooltip_data: item.tooltip_data.trim().into(),
        model_id: item.model_id.trim().into(),
        reasoning_effort: reasoning_effort(&item.reasoning_effort, &custom),
        custom_thinking_efforts: custom,
        open_ai_request_group: infallible(modelchannel::normalize_open_ai_request_group(
            kind.clone(),
            endpoint.clone(),
            protocol_group.clone(),
        )),
        open_ai_endpoint: endpoint,
        protocol_group,
        context_window_tokens: context_window(&item.model_id, item.context_window_tokens),
        max_completion_tokens: non_negative(item.max_completion_tokens),
        anthropic_auth_mode: infallible(modelchannel::normalize_anthropic_auth_mode(
            item.anthropic_auth_mode.clone(),
        )),
        anthropic_max_tokens: non_negative(item.anthropic_max_tokens),
        thinking_budget_tokens: non_negative(item.thinking_budget_tokens),
        pricing: item.pricing.clone(),
        fast_mode: item.fast_mode,
        open_ai_service_tier: item.open_ai_service_tier.trim().into(),
        model_catalog_url: item.model_catalog_url.trim().into(),
        balance_query_url: item.balance_query_url.trim().into(),
        balance_query_field: item.balance_query_field.trim().into(),
        balance_query_headers: item.balance_query_headers.clone(),
        tool_call_mode: lower(&item.tool_call_mode),
        max_concurrency_per_key: non_negative(item.max_concurrency_per_key),
        balance_profile: lower(&item.balance_profile),
        balance_access_token: item.balance_access_token.trim().into(),
        balance_user_id: item.balance_user_id.trim().into(),
        balance_coding_plan_provider: lower(&item.balance_coding_plan_provider),
        compatibility_kind: lower(&item.compatibility_kind),
        custom_headers_enabled: item.custom_headers_enabled,
        custom_headers_json: item.custom_headers_json.trim().into(),
        disabled: item.disabled,
        kind,
        ..Default::default()
    };
    if openai {
        next.open_ai_extra_params_enabled = item.open_ai_extra_params_enabled;
        next.open_ai_extra_params_json = item.open_ai_extra_params_json.trim().into();
    } else if next.kind == "anthropic" {
        next.anthropic_thinking_effort = anthropic_thinking_effort(&item.anthropic_thinking_effort);
        next.anthropic_extra_params_enabled = item.anthropic_extra_params_enabled;
        next.anthropic_extra_params_json = item.anthropic_extra_params_json.trim().into();
    }
    validate(&next)?;
    Ok(next)
}

/// The order matters: like the Go `switch` it replaces, only the first matching
/// arm runs, so an arm that validates JSON skips every later check.
fn validate(next: &ModelAdapterConfig) -> Result<(), ConfigError> {
    let openai = next.kind == "openai";
    let gemini = next.kind == "gemini";
    let anthropic = next.kind == "anthropic";
    let tool_mode = next.tool_call_mode.as_str();
    let (key, message) = match () {
        _ if next.display_name.is_empty() => (
            "error.model_adapter.display_name_required",
            "模型适配器 displayName 不能为空",
        ),
        _ if next.kind.is_empty() => (
            "error.model_adapter.type_invalid",
            "模型适配器 type 仅支持 openai、anthropic 或 gemini",
        ),
        _ if next.api_key.is_empty() => (
            "error.model_adapter.api_key_required",
            "模型适配器 apiKey 不能为空",
        ),
        _ if next.tooltip_data.is_empty() => (
            "error.model_adapter.tooltip_required",
            "模型适配器 tooltipData 不能为空",
        ),
        _ if next.model_id.is_empty() => (
            "error.model_adapter.model_id_required",
            "模型适配器 modelID 不能为空",
        ),
        _ if next.protocol_mode.is_empty() => (
            "error.model_adapter.protocol_mode_invalid",
            "模型适配器 protocolMode 仅支持 auto 或 fixed",
        ),
        _ if next.protocol_group.is_empty() => (
            "error.model_adapter.protocol_group_invalid",
            "模型适配器 protocolGroup 与 provider 不匹配",
        ),
        _ if openai && next.reasoning_effort.is_empty() => (
            "error.model_adapter.reasoning_effort_invalid",
            "模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max 或自定义思考档位（customThinkingEfforts）内的值",
        ),
        _ if gemini && next.reasoning_effort.is_empty() => (
            "error.model_adapter.reasoning_effort_invalid",
            "模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max",
        ),
        _ if openai && next.open_ai_endpoint.is_empty() => (
            "error.model_adapter.endpoint_invalid",
            "模型适配器 openAIEndpoint 仅支持 /v1/responses、/v1/chat/completions 或 /custom（自定义路径）",
        ),
        _ if openai && next.open_ai_request_group.is_empty() => (
            "error.model_adapter.request_group_invalid",
            "模型适配器 openAIRequestGroup 仅支持 responses、chat_completions、chat_completions_compat",
        ),
        _ if openai && next.open_ai_extra_params_enabled => {
            return json_object(&next.open_ai_extra_params_json, "openAIExtraParamsJSON").map(drop);
        }
        _ if next.custom_headers_enabled => return validate_headers(&next.custom_headers_json),
        _ if next.anthropic_auth_mode.is_empty() => (
            "error.model_adapter.anthropic_auth_mode_invalid",
            "模型适配器 anthropicAuthMode 仅支持 legacy_dual、auto、x_api_key 或 bearer",
        ),
        _ if anthropic && next.anthropic_extra_params_enabled => {
            return json_object(
                &next.anthropic_extra_params_json,
                "anthropicExtraParamsJSON",
            )
            .map(drop);
        }
        _ if !matches!(tool_mode, "" | "native" | "xml_prompt") => (
            "error.model_adapter.tool_call_mode_invalid",
            "模型适配器 toolCallMode 仅支持 native 或 xml_prompt",
        ),
        _ if anthropic && next.anthropic_thinking_effort.is_empty() => (
            "error.model_adapter.thinking_effort_invalid",
            "模型适配器 anthropicThinkingEffort 仅支持 low、medium、high、xhigh、max",
        ),
        _ => return Ok(()),
    };
    Err(invalid(key, message))
}

/// Validates the adapter list and merges entries describing the same channel.
pub fn normalize_model_adapters(
    input: &[ModelAdapterConfig],
) -> Result<Vec<ModelAdapterConfig>, ConfigError> {
    let mut channels = Channels::default();
    for item in input {
        let source = infallible(runtime::normalize_model_source(item.source.clone()));
        if source.is_empty() {
            return Err(invalid(
                "error.model_adapter.source_invalid",
                "模型适配器 source 仅支持 third_party 或 cursor_account",
            ));
        }
        let scope = infallible(runtime::normalize_credential_scope(
            source.clone(),
            item.credential_scope.clone(),
        ));
        if scope.is_empty() {
            return Err(invalid(
                "error.model_adapter.credential_scope_invalid",
                "模型适配器 credentialScope 与 source 不匹配",
            ));
        }
        let explicit_id = item.id.trim();
        if source == CURSOR_ACCOUNT {
            let next = cursor_account_adapter(item, source, scope)?;
            let identity = channel_identity(&next);
            channels.insert(next, identity.clone(), explicit_id, identity)?;
            continue;
        }
        let next = third_party_adapter(item, source, scope)?;
        let identity = dedupe_identity(&next);
        let fallback_id = stable_id(&next);
        if let Some((index, duplicate)) =
            channels.insert(next, identity, explicit_id, fallback_id)?
        {
            fill_blanks(&mut channels.adapters[index], duplicate);
        }
    }
    Ok(channels.adapters)
}
