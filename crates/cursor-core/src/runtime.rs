//! The Rust port of `internal/runtime/` (local_runtime.go normalize funcs).
//!
//! `NormalizeModelAdapterConfigs` calls into `internal/modelchannel` and
//! `internal/modelcontext` — both already ported. They are wired as path
//! dependencies so the port stays single-source; the dep crates export `rlib`
//! alongside their `cdylib`.

use serde_json::{Map, Value, json};

// Dependency ports are pulled in by file, not by crate: the dep crates export
// `rust_anything_call`/`rust_anything_free` cdylib symbols which would collide
// with ours at link time (LNK2005). `#[path]` compiles their port.rs inside
// this crate so only the pure logic is shared. dead_code is allowed because
// only a subset of each dep's exports is called here.
#[allow(dead_code)]
use crate::modelchannel as mc;
#[allow(dead_code)]
use crate::modelcontext as mx;

const MODEL_SOURCE_THIRD_PARTY: &str = "third_party";
const MODEL_SOURCE_CURSOR_ACCOUNT: &str = "cursor_account";
const CREDENTIAL_SCOPE_ADAPTER_API_KEY: &str = "adapter_api_key";
const CREDENTIAL_SCOPE_CURSOR_ACCOUNT: &str = "cursor_account";

/// Port of `NormalizeModelSource` (`internal/runtime/local_runtime.go:33`).
pub fn normalize_model_source(value: String) -> Result<String, String> {
    Ok(match go_lower(value.trim()).as_str() {
        "" | MODEL_SOURCE_THIRD_PARTY => MODEL_SOURCE_THIRD_PARTY.to_string(),
        MODEL_SOURCE_CURSOR_ACCOUNT => MODEL_SOURCE_CURSOR_ACCOUNT.to_string(),
        _ => String::new(),
    })
}

/// Port of `NormalizeCredentialScope` (`internal/runtime/local_runtime.go:44`).
pub fn normalize_credential_scope(source: String, value: String) -> Result<String, String> {
    if normalize_model_source(source)? == MODEL_SOURCE_CURSOR_ACCOUNT {
        return Ok(CREDENTIAL_SCOPE_CURSOR_ACCOUNT.to_string());
    }
    Ok(match go_lower(value.trim()).as_str() {
        "" | CREDENTIAL_SCOPE_ADAPTER_API_KEY => CREDENTIAL_SCOPE_ADAPTER_API_KEY.to_string(),
        _ => String::new(),
    })
}

// ---------- ModelAdapterConfig ----------

fn get_str<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn get_bool(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn get_i64(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

/// In Go, `Pricing *ModelPricing` keeps only the fields the struct declares.
/// serde also drops unknown fields, so cloning the Value node matches.
fn get_pricing(v: &Value) -> Value {
    match v.get("pricing") {
        Some(p) if p.is_object() => p.clone(),
        _ => Value::Null,
    }
}

fn map_get_str<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

fn map_get_bool(m: &Map<String, Value>, k: &str) -> bool {
    m.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn map_get_i64(m: &Map<String, Value>, k: &str) -> i64 {
    m.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn get_string_list(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Every emitted field, in the Go struct's field order; `omitempty` fields are
/// emitted unconditionally because the wire schema ignores it.
fn adapter_json(item: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for key in [
        "id",
        "source",
        "credentialScope",
        "displayName",
        "groupName",
        "type",
        "supplierID",
        "protocolMode",
        "protocolGroup",
        "baseURL",
        "apiKey",
        "tooltipData",
        "modelID",
        "reasoningEffort",
        "openAIEndpoint",
        "openAIRequestGroup",
        "openAIExtraParamsJSON",
        "customHeadersJSON",
        "anthropicExtraParamsJSON",
        "anthropicAuthMode",
        "anthropicThinkingEffort",
        "openAIServiceTier",
    ] {
        out.insert(key.to_string(), json!(map_get_str(item, key)));
    }
    out.insert(
        "customThinkingEfforts".to_string(),
        match item.get("customThinkingEfforts") {
            Some(Value::Array(a)) => json!(a),
            _ => Value::Null,
        },
    );
    for key in [
        "openAIExtraParamsEnabled",
        "customHeadersEnabled",
        "anthropicExtraParamsEnabled",
        "fastMode",
        "disabled",
    ] {
        out.insert(key.to_string(), json!(map_get_bool(item, key)));
    }
    for key in [
        "contextWindowTokens",
        "maxCompletionTokens",
        "anthropicMaxTokens",
        "thinkingBudgetTokens",
    ] {
        out.insert(key.to_string(), json!(map_get_i64(item, key)));
    }
    let pricing = match item.get("pricing") {
        Some(p) if p.is_object() => p.clone(),
        _ => Value::Null,
    };
    out.insert("pricing".to_string(), pricing);
    Value::Object(out)
}

/// Mutable view used while building a normalized adapter.
#[derive(Default)]
struct Next {
    map: Map<String, Value>,
}

impl Next {
    fn set_str(&mut self, key: &str, value: String) {
        self.map.insert(key.to_string(), json!(value));
    }
    fn set_bool(&mut self, key: &str, value: bool) {
        self.map.insert(key.to_string(), json!(value));
    }
    fn set_i64(&mut self, key: &str, value: i64) {
        self.map.insert(key.to_string(), json!(value));
    }
    fn set(&mut self, key: &str, value: Value) {
        self.map.insert(key.to_string(), value);
    }
    fn get_str(&self, key: &str) -> String {
        self.map
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }
    fn get_i64(&self, key: &str) -> i64 {
        self.map.get(key).and_then(Value::as_i64).unwrap_or(0)
    }
    fn get_bool(&self, key: &str) -> bool {
        self.map.get(key).and_then(Value::as_bool).unwrap_or(false)
    }
}

fn trim(v: &Value, key: &str) -> String {
    get_str(v, key).trim().to_string()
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

fn normalize_max_completion_tokens(value: i64) -> i64 {
    if value <= 0 { 0 } else { value }
}

fn normalize_model_adapter_type(value: &str) -> String {
    match go_lower(value.trim()).as_str() {
        "openai" => "openai".to_string(),
        "anthropic" => "anthropic".to_string(),
        "gemini" => "gemini".to_string(),
        _ => String::new(),
    }
}

fn normalize_reasoning_effort(value: &str) -> String {
    match go_lower(value.trim()).as_str() {
        "" | "medium" => "medium".to_string(),
        "low" | "high" | "xhigh" | "max" => go_lower(value.trim()),
        _ => String::new(),
    }
}

fn normalize_reasoning_effort_with_custom(value: &str, custom: &[String]) -> String {
    if mx::contains_custom_thinking_effort(custom.to_vec(), value.to_string()).unwrap_or(false) {
        return go_lower(value.trim());
    }
    normalize_reasoning_effort(value)
}

fn normalize_anthropic_thinking_effort(value: &str) -> String {
    match go_lower(value.trim()).as_str() {
        "" | "xhigh" => "xhigh".to_string(),
        "low" | "medium" | "high" | "max" => go_lower(value.trim()),
        _ => String::new(),
    }
}

fn first_non_empty_protocol_group(values: &[&str]) -> String {
    for v in values {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    String::new()
}

/// `modelAdapterIdentity`: BuildSourcedChannelID + "\n" + groupName applied by caller.
fn model_adapter_identity(next: &Map<String, Value>) -> Result<String, String> {
    mc::build_sourced_channel_id(
        get_str_val(next, "source"),
        get_str_val(next, "baseURL"),
        get_str_val(next, "modelID"),
        get_str_val(next, "apiKey"),
        get_str_val(next, "displayName"),
        get_str_val(next, "openAIEndpoint"),
    )
}

fn get_str_val(m: &Map<String, Value>, key: &str) -> String {
    m.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn validate_json_map(value: &str, field_name: &str) -> Result<(), String> {
    let text = value.trim();
    if text.is_empty() {
        return Err(format!("模型适配器 {} 不能为空", field_name));
    }
    // Go json.Unmarshal into `map[string]any`: non-object JSON ("[1]", "5",
    // `"x"`) yields a type error reported as "必须是合法 JSON 对象"; a JSON
    // `null` yields a nil map reported as "必须是 JSON 对象". serde parses the
    // value fine, so the distinction is made here, not by the parse error.
    match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() => Ok(()),
        Ok(Value::Null) => Err(format!("模型适配器 {} 必须是 JSON 对象", field_name)),
        _ => Err(format!("模型适配器 {} 必须是合法 JSON 对象", field_name)),
    }
}

fn validate_headers_json(value: &str) -> Result<(), String> {
    let text = value.trim();
    validate_json_map(text, "customHeadersJSON")?;
    let parsed: std::collections::HashMap<String, Value> = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(_) => {
            return Err("模型适配器 customHeadersJSON 的值必须是字符串".to_string());
        }
    };
    for (k, v) in &parsed {
        if !v.is_string() {
            return Err("模型适配器 customHeadersJSON 的值必须是字符串".to_string());
        }
        if k.trim().is_empty() {
            return Err("模型适配器 customHeadersJSON 的请求头名称不能为空".to_string());
        }
    }
    Ok(())
}

/// Port of `NormalizeModelAdapterConfigs` (`internal/runtime/local_runtime.go:147`).
pub fn normalize_model_adapter_configs(
    input: Option<Vec<serde_json::Value>>,
) -> Result<Vec<serde_json::Value>, String> {
    let input = input.unwrap_or_default();
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut normalized: Vec<Map<String, Value>> = Vec::with_capacity(input.len());
    let mut channel_index_by_id: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut identity_by_adapter_id: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut explicit_id_by_identity: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for item in &input {
        let item_obj = item.as_object().cloned().unwrap_or_default();
        let item_v = Value::Object(item_obj.clone());
        let source = normalize_model_source(get_str(&item_v, "source").to_string())?;
        if source.is_empty() {
            return Err("模型适配器 source 仅支持 third_party 或 cursor_account".to_string());
        }
        let credential_scope = normalize_credential_scope(
            source.clone(),
            get_str(&item_v, "credentialScope").to_string(),
        )?;
        if credential_scope.is_empty() {
            return Err("模型适配器 credentialScope 与 source 不匹配".to_string());
        }

        if source == MODEL_SOURCE_CURSOR_ACCOUNT {
            if !trim(&item_v, "baseURL").is_empty()
                || !trim(&item_v, "apiKey").is_empty()
                || get_bool(&item_v, "customHeadersEnabled")
                || !trim(&item_v, "customHeadersJSON").is_empty()
            {
                return Err(
                    "Cursor 账户模型不能配置第三方接口地址、API Key 或自定义请求头".to_string(),
                );
            }
            let mut next = Next::default();
            next.set_str("source", source.clone());
            next.set_str("credentialScope", credential_scope);
            next.set_str("displayName", trim(&item_v, "displayName"));
            next.set_str("groupName", trim(&item_v, "groupName"));
            next.set_str("type", MODEL_SOURCE_CURSOR_ACCOUNT.to_string());
            next.set_str("tooltipData", trim(&item_v, "tooltipData"));
            next.set_str("modelID", trim(&item_v, "modelID"));
            let ctx = mx::resolve(
                get_str(&item_v, "modelID").to_string(),
                normalize_max_completion_tokens(get_i64(&item_v, "contextWindowTokens")),
            )?;
            next.set_i64("contextWindowTokens", ctx);
            next.set_i64(
                "maxCompletionTokens",
                normalize_max_completion_tokens(get_i64(&item_v, "maxCompletionTokens")),
            );
            next.set("pricing", get_pricing(&item_v));
            if next.get_str("tooltipData").is_empty() {
                next.set_str("tooltipData", "Cursor 账户模型".to_string());
            }
            if next.get_str("displayName").is_empty() || next.get_str("modelID").is_empty() {
                return Err("Cursor 账户模型 displayName 和 modelID 不能为空".to_string());
            }
            let identity = format!(
                "{}\n{}",
                model_adapter_identity(&next.map)?,
                next.get_str("groupName").trim()
            );
            let explicit_id = trim(&item_v, "id");
            let mut next_id = explicit_id.clone();
            if next_id.is_empty() {
                next_id = identity.clone();
            }
            next.set_str("id", next_id.clone());
            if let Some(owner) = identity_by_adapter_id.get(&next_id)
                && *owner != identity
            {
                return Err("模型适配器 id 不能被不同模型配置重复使用".to_string());
            }
            if let Some(&existing_index) = channel_index_by_id.get(&identity) {
                if !explicit_id.is_empty() {
                    let mut existing = normalized[existing_index].clone();
                    if let Some(prev) = explicit_id_by_identity.get(&identity)
                        && !prev.is_empty()
                        && *prev != explicit_id
                    {
                        return Err("相同模型连接不能配置不同的持久化 id".to_string());
                    }
                    let existing_id = get_str_val(&existing, "id");
                    if existing_id != explicit_id {
                        identity_by_adapter_id.remove(&existing_id);
                        existing.insert("id".to_string(), json!(explicit_id.clone()));
                        identity_by_adapter_id.insert(explicit_id.clone(), identity.clone());
                        explicit_id_by_identity.insert(identity.clone(), explicit_id.clone());
                        normalized[existing_index] = existing;
                    }
                }
                continue;
            }
            channel_index_by_id.insert(identity.clone(), normalized.len());
            identity_by_adapter_id.insert(next_id, identity.clone());
            if !explicit_id.is_empty() {
                explicit_id_by_identity.insert(identity, explicit_id);
            }
            normalized.push(next.map);
            continue;
        }

        // third_party path
        let base_url = mc::normalize_base_url(get_str(&item_v, "baseURL").to_string())?;
        let next_type = normalize_model_adapter_type(get_str(&item_v, "type"));
        let custom_efforts: Vec<String> = {
            let raw = get_string_list(&item_v, "customThinkingEfforts");
            let normalized_val = mx::normalize_custom_thinking_efforts(Some(raw))?;
            let list: Vec<String> = match normalized_val {
                Value::Array(a) => a
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            };
            if next_type != "openai" {
                Vec::new()
            } else {
                list
            }
        };
        let protocol_mode =
            mc::normalize_protocol_mode(get_str(&item_v, "protocolMode").to_string())?;
        let protocol_group = mc::resolve_protocol_group(
            protocol_mode.clone(),
            next_type.clone(),
            get_str(&item_v, "modelID").to_string(),
            base_url.clone(),
            get_str(&item_v, "openAIEndpoint").to_string(),
            first_non_empty_protocol_group(&[
                get_str(&item_v, "protocolGroup"),
                get_str(&item_v, "openAIRequestGroup"),
            ]),
        )?;
        let mut open_ai_endpoint = mc::normalize_open_ai_endpoint(
            next_type.clone(),
            get_str(&item_v, "openAIEndpoint").to_string(),
        )?;
        if next_type == "openai" && open_ai_endpoint != "/custom" {
            open_ai_endpoint =
                mc::open_ai_endpoint_for_protocol_group(protocol_group.clone(), open_ai_endpoint)?;
        }

        let mut next = Next::default();
        next.set_str("source", source.clone());
        next.set_str("credentialScope", credential_scope);
        next.set_str("displayName", trim(&item_v, "displayName"));
        next.set_str("groupName", trim(&item_v, "groupName"));
        next.set_str("type", next_type.clone());
        next.set_str("supplierID", trim(&item_v, "supplierID"));
        next.set_str("protocolMode", protocol_mode);
        next.set_str("protocolGroup", protocol_group.clone());
        next.set_str("baseURL", base_url.clone());
        next.set_str("apiKey", trim(&item_v, "apiKey"));
        next.set_str("tooltipData", trim(&item_v, "tooltipData"));
        next.set_str("modelID", trim(&item_v, "modelID"));
        next.set_str(
            "reasoningEffort",
            normalize_reasoning_effort_with_custom(
                get_str(&item_v, "reasoningEffort"),
                &custom_efforts,
            ),
        );
        next.set(
            "customThinkingEfforts",
            if custom_efforts.is_empty() {
                Value::Null
            } else {
                json!(custom_efforts)
            },
        );
        next.set_str("openAIEndpoint", open_ai_endpoint.clone());
        next.set_str(
            "openAIRequestGroup",
            mc::normalize_open_ai_request_group(
                next_type.clone(),
                open_ai_endpoint.clone(),
                protocol_group.clone(),
            )?,
        );
        next.set_i64(
            "contextWindowTokens",
            mx::resolve(
                get_str(&item_v, "modelID").to_string(),
                normalize_max_completion_tokens(get_i64(&item_v, "contextWindowTokens")),
            )?,
        );
        next.set_i64(
            "maxCompletionTokens",
            normalize_max_completion_tokens(get_i64(&item_v, "maxCompletionTokens")),
        );
        next.set_str(
            "anthropicAuthMode",
            mc::normalize_anthropic_auth_mode(get_str(&item_v, "anthropicAuthMode").to_string())?,
        );
        next.set_i64(
            "anthropicMaxTokens",
            normalize_max_completion_tokens(get_i64(&item_v, "anthropicMaxTokens")),
        );
        next.set_i64(
            "thinkingBudgetTokens",
            normalize_max_completion_tokens(get_i64(&item_v, "thinkingBudgetTokens")),
        );
        next.set("pricing", get_pricing(&item_v));
        next.set_bool("fastMode", get_bool(&item_v, "fastMode"));
        next.set_str("openAIServiceTier", trim(&item_v, "openAIServiceTier"));

        if next_type == "openai" {
            next.set_bool(
                "openAIExtraParamsEnabled",
                get_bool(&item_v, "openAIExtraParamsEnabled"),
            );
            next.set_str(
                "openAIExtraParamsJSON",
                trim(&item_v, "openAIExtraParamsJSON"),
            );
        } else if next_type == "anthropic" {
            next.set_str(
                "anthropicThinkingEffort",
                normalize_anthropic_thinking_effort(get_str(&item_v, "anthropicThinkingEffort")),
            );
            next.set_bool(
                "anthropicExtraParamsEnabled",
                get_bool(&item_v, "anthropicExtraParamsEnabled"),
            );
            next.set_str(
                "anthropicExtraParamsJSON",
                trim(&item_v, "anthropicExtraParamsJSON"),
            );
        }
        next.set_bool(
            "customHeadersEnabled",
            get_bool(&item_v, "customHeadersEnabled"),
        );
        next.set_str("customHeadersJSON", trim(&item_v, "customHeadersJSON"));

        // validations (Go switch order)
        if next.get_str("displayName").is_empty() {
            return Err("模型适配器 displayName 不能为空".to_string());
        }
        if next.get_str("type").is_empty() {
            return Err("模型适配器 type 仅支持 openai、anthropic 或 gemini".to_string());
        }
        if next.get_str("apiKey").is_empty() {
            return Err("模型适配器 apiKey 不能为空".to_string());
        }
        if next.get_str("tooltipData").is_empty() {
            return Err("模型适配器 tooltipData 不能为空".to_string());
        }
        if next.get_str("modelID").is_empty() {
            return Err("模型适配器 modelID 不能为空".to_string());
        }
        if next.get_str("protocolMode").is_empty() {
            return Err("模型适配器 protocolMode 仅支持 auto 或 fixed".to_string());
        }
        if next.get_str("protocolGroup").is_empty() {
            return Err("模型适配器 protocolGroup 与 provider 不匹配".to_string());
        }
        if next.get_str("type") == "openai" && next.get_str("reasoningEffort").is_empty() {
            return Err(
                "模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max".to_string(),
            );
        }
        if next.get_str("type") == "gemini" && next.get_str("reasoningEffort").is_empty() {
            return Err(
                "模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max".to_string(),
            );
        }
        if next.get_str("type") == "openai" && next.get_str("openAIEndpoint").is_empty() {
            return Err(
                "模型适配器 openAIEndpoint 仅支持 /v1/responses 或 /v1/chat/completions"
                    .to_string(),
            );
        }
        if next.get_str("type") == "openai" && next.get_str("openAIRequestGroup").is_empty() {
            return Err(
                "模型适配器 openAIRequestGroup 仅支持 responses、chat_completions、chat_completions_compat"
                    .to_string(),
            );
        }
        if next.get_str("type") == "openai" && next.get_bool("openAIExtraParamsEnabled") {
            validate_json_map(
                &next.get_str("openAIExtraParamsJSON"),
                "openAIExtraParamsJSON",
            )?;
        } else if next.get_bool("customHeadersEnabled") {
            validate_headers_json(&next.get_str("customHeadersJSON"))?;
        } else if next.get_str("anthropicAuthMode").is_empty() {
            return Err(
                "模型适配器 anthropicAuthMode 仅支持 legacy_dual、auto、x_api_key 或 bearer"
                    .to_string(),
            );
        } else if next.get_str("type") == "anthropic"
            && next.get_bool("anthropicExtraParamsEnabled")
        {
            validate_json_map(
                &next.get_str("anthropicExtraParamsJSON"),
                "anthropicExtraParamsJSON",
            )?;
        } else if next.get_str("type") == "anthropic"
            && next.get_str("anthropicThinkingEffort").is_empty()
        {
            return Err(
                "模型适配器 anthropicThinkingEffort 仅支持 low、medium、high、xhigh、max"
                    .to_string(),
            );
        }

        let identity = format!(
            "{}\n{}",
            model_adapter_identity(&next.map)?,
            next.get_str("groupName").trim()
        );
        let mut next_id = identity.clone();
        if next.get_str("anthropicAuthMode") != "legacy_dual" {
            next_id = format!("{}-auth-{}", next_id, next.get_str("anthropicAuthMode"));
        }
        next.set_str("id", next_id.clone());
        let dedupe_key = [
            model_adapter_identity(&next.map)?,
            next.get_str("protocolMode").trim().to_string(),
            next.get_str("protocolGroup").trim().to_string(),
            next.get_str("anthropicAuthMode").trim().to_string(),
            if next.get_bool("customHeadersEnabled") {
                "true".to_string()
            } else {
                "false".to_string()
            },
            next.get_str("customHeadersJSON").trim().to_string(),
        ]
        .join("\n");
        if let Some(owner) = identity_by_adapter_id.get(&next_id)
            && *owner != dedupe_key
        {
            return Err("模型适配器 id 不能被不同模型配置重复使用".to_string());
        }
        if let Some(&existing_index) = channel_index_by_id.get(&dedupe_key) {
            let mut existing = normalized[existing_index].clone();
            if get_str_val(&existing, "groupName").is_empty() {
                existing.insert("groupName".to_string(), json!(next.get_str("groupName")));
            }
            if get_str_val(&existing, "tooltipData").is_empty() {
                existing.insert(
                    "tooltipData".to_string(),
                    json!(next.get_str("tooltipData")),
                );
            }
            if existing
                .get("contextWindowTokens")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                <= 0
            {
                existing.insert(
                    "contextWindowTokens".to_string(),
                    json!(next.get_i64("contextWindowTokens")),
                );
            }
            if existing.get("pricing").map(Value::is_null).unwrap_or(true) {
                existing.insert(
                    "pricing".to_string(),
                    next.map.get("pricing").cloned().unwrap_or(Value::Null),
                );
            }
            normalized[existing_index] = existing;
            continue;
        }
        channel_index_by_id.insert(dedupe_key.clone(), normalized.len());
        identity_by_adapter_id.insert(next_id, dedupe_key);
        normalized.push(next.map);
    }

    Ok(normalized.into_iter().map(|m| adapter_json(&m)).collect())
}

/// The effort settings of one model adapter, as far as menus need them.
#[derive(Debug, Clone, Default)]
pub struct AdapterEffort {
    pub adapter_type: String,
    pub reasoning_effort: String,
    pub anthropic_thinking_effort: String,
    pub custom_thinking_efforts: Vec<String>,
    /// Applies to the Grok Build catalogue copy only, never to the provider.
    pub picker_effort_limit: String,
}

impl AdapterEffort {
    fn is_type(&self, wanted: &str) -> bool {
        self.adapter_type.trim().eq_ignore_ascii_case(wanted)
    }

    fn configured_effort(&self) -> String {
        let known = |raw: &str| match raw.trim().to_lowercase().as_str() {
            value @ ("disabled" | "low" | "medium" | "high" | "xhigh" | "max") => {
                Some(value.to_string())
            }
            "disable" | "off" | "none" | "false" | "no" | "0" => Some("disabled".to_string()),
            _ => None,
        };
        if self.is_type("anthropic") {
            return known(&self.anthropic_thinking_effort).unwrap_or_else(|| "xhigh".into());
        }
        known(&self.reasoning_effort)
            .or_else(|| {
                // A channel may default to one of its custom efforts.
                mx::normalize_custom_thinking_effort(self.reasoning_effort.clone())
                    .ok()
                    .filter(|custom| !custom.is_empty())
            })
            .unwrap_or_else(|| "medium".into())
    }

    /// A copy limited for the Grok Build picker by the channel and the policy.
    pub fn for_grok_picker(&self, policy_maximum: &str) -> Self {
        let policy = mx::normalize_standard_thinking_effort(policy_maximum);
        let configured = self.configured_effort();
        let mut limit = mx::normalize_standard_thinking_effort(&configured);
        if limit.is_empty() {
            limit = policy;
        }
        Self {
            picker_effort_limit: mx::cap_thinking_effort(limit, policy).to_string(),
            ..self.clone()
        }
    }

    pub fn default_thinking_effort(&self) -> String {
        let configured = self.configured_effort();
        mx::cap_thinking_effort(&configured, &self.picker_effort_limit).to_string()
    }

    /// The efforts a model menu offers, in order.
    pub fn thinking_effort_values(&self) -> Vec<String> {
        let mut values: Vec<String> = ["disabled", "low", "medium", "high", "xhigh"]
            .map(String::from)
            .to_vec();
        if self.is_type("openai") || self.is_type("anthropic") {
            values.push("max".into());
        }
        // Custom efforts sit just below `max`.
        let custom: Vec<String> =
            mx::normalize_custom_thinking_efforts(Some(self.custom_thinking_efforts.clone()))
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
        let at = values
            .iter()
            .position(|v| v == "max")
            .unwrap_or(values.len());
        values.splice(at..at, custom);
        let default = self.default_thinking_effort();
        if !values.contains(&default) {
            values.push(default);
        }
        if !self.picker_effort_limit.is_empty() {
            values.retain(|v| mx::cap_thinking_effort(v, &self.picker_effort_limit) == v);
        }
        values
    }
}

pub fn thinking_effort_display_name(value: &str) -> String {
    match value.trim().to_lowercase().as_str() {
        "disabled" => "Disabled",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        _ => return value.trim().to_string(),
    }
    .to_string()
}

/// One selectable model of the Grok Build menu. Deliberately carries no address,
/// header or key of the provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokBuildModel {
    pub id: String,
    pub name: String,
    pub model: String,
    pub group_name: String,
    pub effort: String,
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokBuildChoice {
    /// Empty means Auto.
    pub id: String,
    pub effort: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokBuildMenu {
    pub enabled: bool,
    pub profile: String,
    pub models: Vec<GrokBuildModel>,
    pub default_id: String,
    pub override_id: String,
    pub default_effort: String,
    pub override_effort: String,
}

impl GrokBuildMenu {
    pub fn find(&self, id: &str) -> Option<&GrokBuildModel> {
        self.models.iter().find(|m| m.id == id)
    }

    /// A disabled channel keeps its id, so the caller can ask for a new choice
    /// instead of silently sending the chat to another provider.
    pub fn current_id(&self) -> &str {
        [&self.override_id, &self.default_id]
            .into_iter()
            .find(|id| !id.is_empty())
            .map(String::as_str)
            .or_else(|| self.models.first().map(|m| m.id.as_str()))
            .unwrap_or_default()
    }

    pub fn accepts(&self, choice: &GrokBuildChoice) -> bool {
        if !self.enabled || self.models.is_empty() {
            return false;
        }
        if choice.id.is_empty() {
            return choice.effort.is_empty();
        }
        self.find(&choice.id)
            .is_some_and(|m| choice.effort.is_empty() || m.efforts.contains(&choice.effort))
    }

    pub fn current_choice(&self) -> GrokBuildChoice {
        let effort = if self.override_id.is_empty() {
            &self.default_effort
        } else {
            &self.override_effort
        };
        let mut choice = GrokBuildChoice {
            id: self.current_id().to_string(),
            effort: effort.clone(),
        };
        if !self.accepts(&choice) {
            choice.effort.clear();
        }
        choice
    }
}
