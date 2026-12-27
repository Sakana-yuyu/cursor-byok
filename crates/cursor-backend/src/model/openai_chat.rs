//! The OpenAI Chat Completions protocol and its many compatible providers.
//!
//! Request building and response parsing only; the caller does the I/O.

use std::collections::{BTreeMap, HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_core::{modelchannel, modelcontext};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::admission::{ToolAdmission, admit_openai};
use super::budget::{self, OutputField};
use super::compatibility::{self, ProviderCompatibility};
use super::go_json;
use super::image;
use super::special_tokens::SpecialTokenStripper;
use super::think_tags::{TaggedPart, ThinkTagParser};
use super::tool_call_id::{namespace_tool_call_id, provider_tool_call_id};
use super::tool_params::{function_name, normalize_descriptor};
use super::tool_schema::{self, SchemaPolicy};
use super::types::PrepareError;
use super::types::{Message, ModelEvent, StreamError, StreamRequest, Usage};
use super::xml_tool_calls::{ScanEvent, XmlToolCallScanner};
use super::xml_tool_protocol;

const COMPAT_GROUP: &str = "chat_completions_compat";
const PROTECTED_EXTRA_PARAMS: [&str; 14] = [
    "model",
    "stream",
    "stream_options",
    "messages",
    "input",
    "instructions",
    "tools",
    "max_tokens",
    "max_completion_tokens",
    "max_output_tokens",
    "reasoning_effort",
    "reasoning",
    "thinking",
    "enable_thinking",
];

/// The URL a streaming request is sent to.
pub fn endpoint_url(base_url: &str) -> String {
    modelchannel::resolve_transport_plan(json!({
        "Provider": "openai",
        "BaseURL": base_url,
        "ProtocolMode": "fixed",
        "ProtocolGroup": "chat_completions",
        "OpenAIEndpoint": "/v1/chat/completions",
        "Stream": true,
    }))
    .ok()
    .and_then(|plan| plan["RequestURL"].as_str().map(String::from))
    .unwrap_or_else(|| base_url.trim().to_string())
}

#[derive(Debug)]
pub struct PreparedRequest {
    /// The exact bytes to send.
    pub body: String,
    pub admission: ToolAdmission,
    /// Set in XML mode: the tool names the parser should accept.
    pub xml_tools: Option<Vec<String>>,
    /// Passed on to the [`StreamParser`].
    pub deepseek: bool,
}

/// Builds the request body and records which tools it offers.
///
/// `explicit_kind` is the channel's `compatibilityKind` setting.
/// `cache_key_limit` is set once a provider has rejected a long
/// `prompt_cache_key` and said how long it may be.
pub fn prepare(
    request: &StreamRequest,
    explicit_kind: &str,
    cache_key_limit: Option<usize>,
) -> Result<PreparedRequest, PrepareError> {
    let base_url = request.base_url.trim().trim_end_matches('/');
    let model = request.upstream_model();
    let policy = compatibility::classify(base_url, model, explicit_kind);
    let mut body = request_body(request, base_url, model, cache_key_limit)?;
    disable_thinking(&mut body, request, &policy, model, false);
    let explicit_cache_key = apply_extra_params(&mut body, request)?;
    normalize_tools(&mut body);
    apply_compatibility(&mut body, &policy, base_url, model, explicit_cache_key);
    let admission = admit_openai(&mut body, &HashMap::new()).map_err(|e| e.to_string())?;
    apply_service_tier(&mut body, request);
    let field = match compatibility::classify(base_url, model, "").max_tokens_field {
        "" => "max_tokens",
        field => field,
    };
    budget::apply(request, &mut body, OutputField::Chat(field))?;
    Ok(PreparedRequest {
        body: go_json::encode(&Value::Object(body)),
        admission,
        deepseek: policy.kind == "deepseek",
        xml_tools: xml_mode(request).then(|| xml_tool_protocol::tool_names(&request.tools)),
    })
}

/// `cursor:<conversation>`, shortened with a digest where a provider needs it.
pub(super) fn cache_key(conversation_id: &str, limit: Option<usize>) -> Option<String> {
    const PREFIX: &str = "cursor:";
    let conversation = conversation_id.trim();
    if conversation.is_empty() {
        return None;
    }
    let key = format!("{PREFIX}{conversation}");
    let Some(limit) = limit.filter(|&limit| limit > 0 && key.len() > limit) else {
        return Some(key);
    };
    let digest = hex::encode(Sha256::digest(conversation));
    if limit <= PREFIX.len() {
        return Some(digest[..limit.min(digest.len())].to_string());
    }
    let keep = (limit - PREFIX.len()).min(digest.len());
    Some(format!("{PREFIX}{}", &digest[..keep]))
}

fn request_body(
    request: &StreamRequest,
    base_url: &str,
    model: &str,
    cache_key_limit: Option<usize>,
) -> Result<Map<String, Value>, String> {
    let thinking = !request.reasoning_effort.trim().is_empty();
    let signal = format!("{base_url} {model}").to_lowercase();
    let kimi = signal.contains("kimi") || signal.contains("moonshot");
    let xml = xml_mode(request);
    let rewritten = xml.then(|| xml_tool_protocol::text_messages(&request.messages));
    let mut messages = rewritten
        .as_deref()
        .unwrap_or(&request.messages)
        .iter()
        .map(|message| wire_message(message, thinking, kimi))
        .collect::<Result<Vec<_>, _>>()?;
    if xml && let Some(catalog) = xml_tool_protocol::catalog(&request.tools) {
        xml_tool_protocol::add_catalog(&mut messages, catalog);
    }

    let mut body = Map::new();
    let mut set = |key: &str, value: Value| body.insert(key.to_string(), value);
    set("model", model.into());
    set(
        "messages",
        if messages.is_empty() {
            Value::Null
        } else {
            messages.into()
        },
    );
    set("stream", true.into());
    // GPT models reject the legacy field, so no limit is sent at all.
    if !model.to_lowercase().contains("gpt") && request.max_tokens != 0 {
        set("max_tokens", request.max_tokens.into());
    }
    if request.openai_request_group.trim() == COMPAT_GROUP {
        set("stream_options", Value::Null);
    } else {
        set("stream_options", json!({ "include_usage": true }));
        if let Some(key) = cache_key(&request.conversation_id, cache_key_limit) {
            set("prompt_cache_key", key.into());
        }
        if thinking {
            set("reasoning_effort", request.reasoning_effort.clone().into());
        }
    }

    let mut seen = HashSet::new();
    let mut tools = Vec::new();
    // In XML mode the tools are described in the prompt instead.
    let native: &[String] = if xml { &[] } else { &request.tools };
    for raw in native {
        let tool: Option<Map<String, Value>> = serde_json::from_str(raw)
            .map_err(|e| format!("decode openai chat tool descriptor failed: {e}"))?;
        let Some(mut tool) = tool else { continue };
        if normalize_descriptor(&mut tool) && seen.insert(descriptor_name(&tool).to_string()) {
            tools.push(Value::Object(tool));
        }
    }
    if !tools.is_empty() {
        body.insert("tools".into(), tools.into());
    }
    Ok(body)
}

fn xml_mode(request: &StreamRequest) -> bool {
    request.tool_call_mode.trim() == xml_tool_protocol::MODE
}

fn descriptor_name(tool: &Map<String, Value>) -> &str {
    function_name(
        tool.get("function")
            .and_then(Value::as_object)
            .unwrap_or(tool),
    )
}

fn wire_message(message: &Message, thinking: bool, kimi: bool) -> Result<Value, String> {
    let role = message.role.trim();
    let mut item = json!({ "role": role, "content": content_value(message)? });
    let reasoning = message.reasoning_content.as_str();
    let has_calls = !message.tool_calls.is_empty();
    let replayed =
        !reasoning.trim().is_empty() || ((thinking || kimi) && role == "assistant" && has_calls);
    if replayed {
        // Kimi rejects a tool call turn with empty reasoning.
        item["reasoning_content"] = if kimi && reasoning.trim().is_empty() && has_calls {
            "tool call".into()
        } else {
            reasoning.into()
        };
    }
    if has_calls {
        item["tool_calls"] = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": provider_tool_call_id(&call.id),
                    "type": call.call_type,
                    "function": {
                        "name": call.function.name,
                        "arguments": call.function.arguments,
                    },
                })
            })
            .collect();
    }
    if !message.tool_call_id.trim().is_empty() {
        item["tool_call_id"] = provider_tool_call_id(&message.tool_call_id).into();
    }
    if !message.name.trim().is_empty() {
        item["name"] = message.name.trim().into();
    }
    Ok(item)
}

/// A plain string, unless an image forces the list form.
fn content_value(message: &Message) -> Result<Value, String> {
    if !message.content_parts.iter().any(|p| p.kind() == "image") {
        if message.content.trim().is_empty() && !message.content_parts.is_empty() {
            let joined: String = message
                .content_parts
                .iter()
                .filter(|p| p.kind() == "text" && !p.text.trim().is_empty())
                .map(|p| p.text.as_str())
                .collect();
            return Ok(joined.into());
        }
        return Ok(message.content.clone().into());
    }
    let mut parts = Vec::new();
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" if part.text.is_empty() => {}
            "text" => parts.push(json!({ "type": "text", "text": part.text })),
            "image" => {
                let (data, media_type) = image::resolve(part.image.as_ref())?;
                // Strict backends require `detail`.
                parts.push(json!({
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:{media_type};base64,{}", STANDARD.encode(data)),
                        "detail": "auto",
                    },
                }));
            }
            _ => {
                return Err(format!(
                    "unsupported openai content part type: {}",
                    part.part_type.trim()
                ));
            }
        }
    }
    Ok(parts.into())
}

pub(super) fn disable_thinking(
    body: &mut Map<String, Value>,
    request: &StreamRequest,
    policy: &ProviderCompatibility,
    model: &str,
    responses: bool,
) {
    if modelcontext::normalize_standard_thinking_effort(&request.thinking_effort) != "disabled" {
        return;
    }
    let mut set = |key: &str, value: Value| {
        body.insert(key.to_string(), value);
    };
    match policy.thinking_disable_kind {
        // Models that always think get the lightest effort instead.
        "thinking_type" if glm_at_least(model, 3) => {
            set("thinking", json!({ "type": "enabled" }));
            set("reasoning_effort", "low".into());
        }
        "thinking_type" => {
            set("thinking", json!({ "type": "disabled" }));
            body.remove("reasoning_effort");
        }
        "enable_thinking" => {
            set("enable_thinking", false.into());
            body.remove("reasoning_effort");
        }
        "reasoning_object_none" => {
            set("reasoning", json!({ "effort": "none" }));
            body.remove("reasoning_effort");
        }
        "reasoning_none" if responses => set("reasoning", json!({ "effort": "none" })),
        "reasoning_none" => set("reasoning_effort", "none".into()),
        _ => {}
    }
}

/// Whether `model` is GLM 5.`minor` or later.
fn glm_at_least(model: &str, minor: u64) -> bool {
    let model = model.trim().to_lowercase();
    let Some(version) = model.strip_prefix("glm") else {
        return false;
    };
    let version = version.strip_prefix('-').unwrap_or(version);
    let digits = |text: &str| {
        let end = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        (text[..end].parse::<u64>().ok(), end)
    };
    let (Some(major), end) = digits(version) else {
        return false;
    };
    let found = version[end..]
        .strip_prefix(['.', '-'])
        .and_then(|rest| digits(rest).0)
        .unwrap_or_default();
    major > 5 || (major == 5 && found >= minor)
}

/// Returns whether the user chose their own `prompt_cache_key`.
pub(super) fn apply_extra_params(
    body: &mut Map<String, Value>,
    request: &StreamRequest,
) -> Result<bool, String> {
    if !request.openai_extra_params_enabled {
        return Ok(false);
    }
    let text = request.openai_extra_params_json.trim();
    if text.is_empty() {
        return Err("openai extra params json is empty".into());
    }
    let extra: Map<String, Value> = serde_json::from_str(text)
        .map_err(|e| format!("openai extra params json must be an object: {e}"))?;
    let explicit_cache_key = extra.contains_key("prompt_cache_key");
    for (key, value) in extra {
        let name = key.trim();
        if !name.is_empty() && !PROTECTED_EXTRA_PARAMS.contains(&name.to_lowercase().as_str()) {
            body.insert(name.to_string(), value);
        }
    }
    Ok(explicit_cache_key)
}

fn normalize_tools(body: &mut Map<String, Value>) {
    let Some(tools) = body.remove("tools") else {
        return;
    };
    let mut seen = HashSet::new();
    let tools: Vec<Value> = match tools {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
    .into_iter()
    .filter_map(|item| match item {
        Value::Object(mut tool) => (normalize_descriptor(&mut tool)
            && seen.insert(descriptor_name(&tool).to_string()))
        .then_some(Value::Object(tool)),
        _ => None,
    })
    .collect();
    if tools.is_empty() {
        body.remove("tool_choice");
        body.remove("parallel_tool_calls");
        return;
    }
    let valid = body
        .get("tool_choice")
        .is_none_or(|choice| choice_is_valid(choice, &tools));
    if !valid {
        body.remove("tool_choice");
    }
    body.insert("tools".into(), tools.into());
}

fn choice_is_valid(choice: &Value, tools: &[Value]) -> bool {
    match choice {
        Value::Null => true,
        Value::String(text) => matches!(text.trim(), "" | "auto" | "none" | "required"),
        Value::Object(choice) => {
            let name = descriptor_name(choice);
            choice.get("type").and_then(Value::as_str).map(str::trim) == Some("function")
                && !name.is_empty()
                && tools
                    .iter()
                    .filter_map(Value::as_object)
                    .any(|tool| descriptor_name(tool) == name)
        }
        _ => false,
    }
}

fn apply_compatibility(
    body: &mut Map<String, Value>,
    policy: &ProviderCompatibility,
    base_url: &str,
    model: &str,
    explicit_cache_key: bool,
) {
    if policy.strip_private_fields {
        let mut value = Value::Object(std::mem::take(body));
        compatibility::strip_private_fields(&mut value);
        if let Value::Object(stripped) = value {
            *body = stripped;
        }
    }
    normalize_tool_schemas(body, &policy.kind);
    if !policy.prompt_cache_key && !explicit_cache_key {
        body.remove("prompt_cache_key");
    }
    if policy.max_tokens_field != "max_tokens"
        && let Some(limit) = body.remove("max_tokens")
    {
        body.entry("max_completion_tokens").or_insert(limit);
    }
    include_gemini_thoughts(body, base_url);
    if policy.kind.is_empty() {
        return;
    }
    if policy.drop_grok_sampling {
        for key in ["presence_penalty", "frequency_penalty", "stop"] {
            body.remove(key);
        }
    }
    if model.to_lowercase().contains("kimi-k2.7-code") {
        body.insert("thinking".into(), json!({ "type": "enabled" }));
    }
    apply_effort(body, &policy.kind, model);
}

pub(super) fn normalize_tool_schemas(body: &mut Map<String, Value>, kind: &str) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
        let tool_strict = tool.get("strict").and_then(Value::as_bool);
        let has_shape = tool.get("function").is_some_and(Value::is_object);
        let shape = if has_shape {
            match tool.get_mut("function") {
                Some(Value::Object(function)) => function,
                _ => continue,
            }
        } else {
            tool
        };
        let strict = shape.get("strict").and_then(Value::as_bool).or(tool_strict);
        if let Some(parameters) = shape.get_mut("parameters").filter(|v| !v.is_null()) {
            let mut schema_policy = SchemaPolicy::for_kind(kind);
            schema_policy.strict = strict == Some(true);
            tool_schema::normalize(schema_policy, parameters);
        }
    }
}

/// Gemini's OpenAI endpoint returns thought summaries only when asked.
fn include_gemini_thoughts(body: &mut Map<String, Value>, base_url: &str) {
    if !base_url
        .to_lowercase()
        .contains("generativelanguage.googleapis.com")
    {
        return;
    }
    let Some(effort) = body.get("reasoning_effort").and_then(Value::as_str) else {
        return;
    };
    if matches!(
        effort.trim().to_lowercase().as_str(),
        "" | "none" | "disabled" | "off" | "false" | "0"
    ) {
        return;
    }
    /// The object at `key`, replacing anything else found there.
    fn object<'a>(parent: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
        let slot = parent.entry(key).or_insert(Value::Null);
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        match slot {
            Value::Object(object) => object,
            _ => unreachable!("replaced above"),
        }
    }
    let config = object(
        object(object(body, "extra_body"), "google"),
        "thinking_config",
    );
    config.entry("include_thoughts").or_insert(true.into());
}

/// Each provider spells the reasoning effort its own way.
fn apply_effort(body: &mut Map<String, Value>, kind: &str, model: &str) {
    let Some(value) = body.get("reasoning_effort") else {
        return;
    };
    let effort = value.as_str().unwrap_or_default().trim().to_lowercase();
    let effort = effort.as_str();
    let lower = model.trim().to_lowercase();
    let mut thinking = false;
    let mut replacement = None;
    match kind {
        "xai" => {
            // Relay names such as `cursor-grok-*` are rejected with it.
            let official = modelcontext::normalize_model_id(model.to_string())
                .is_ok_and(|id| id.starts_with("grok"));
            replacement = Some(
                official
                    .then(|| grok_effort(model, effort))
                    .flatten()
                    .flatten(),
            );
        }
        "kimi" if lower.contains("kimi-k3") => {
            replacement = Some(Some(match effort {
                "low" => "low".into(),
                "high" | "medium" | "xhigh" => "high".into(),
                _ => "max".into(),
            }));
        }
        "kimi" => {
            replacement = Some(None);
            thinking = true;
        }
        "openrouter" => {
            let effort = match effort {
                "low" | "medium" | "high" | "xhigh" | "max" => effort,
                _ => "high",
            };
            let reasoning = json!({ "effort": effort });
            body.remove("reasoning_effort");
            body.insert("reasoning".into(), reasoning);
        }
        "siliconflow" | "qwen" => {
            body.remove("reasoning_effort");
            body.insert("enable_thinking".into(), true.into());
        }
        "deepseek" => {
            // Reasoner models only take the on/off switch.
            if lower.contains("reasoner") || lower.contains("r1") {
                replacement = Some(None);
            }
            thinking = true;
        }
        "zhipu" => {
            replacement = Some(glm_at_least(model, 2).then(|| {
                if glm_at_least(model, 3) {
                    match effort {
                        "low" => "low".into(),
                        "medium" | "high" => "high".into(),
                        _ => "max".into(),
                    }
                } else {
                    match effort {
                        "low" | "medium" | "high" | "xhigh" | "max" => effort.to_string(),
                        _ => "max".into(),
                    }
                }
            }));
            thinking = true;
        }
        "stepfun" if lower.contains("2603") => {
            replacement = Some(Some(if effort == "low" { "low" } else { "high" }.into()));
        }
        "stepfun" => {
            replacement = Some(None);
            thinking = true;
        }
        _ => {}
    }
    match replacement {
        Some(Some(effort)) => {
            body.insert("reasoning_effort".into(), Value::String(effort));
        }
        Some(None) => {
            body.remove("reasoning_effort");
        }
        None => {}
    }
    if thinking {
        body.entry("thinking")
            .or_insert_with(|| json!({ "type": "enabled" }));
    }
}

/// The effort to send a Grok model, when the built-in catalog knows the model:
/// `Some(None)` means it takes none.
pub(super) fn grok_effort(model: &str, effort: &str) -> Option<Option<String>> {
    let found = modelcontext::lookup(model.to_string()).ok()?;
    let capability = &found["Capability"];
    if capability["Source"] != "builtin_catalog" {
        return None;
    }
    let listed: Vec<String> =
        serde_json::from_value(capability["ReasoningEfforts"].clone()).unwrap_or_default();
    let Some(highest) = listed.last().cloned() else {
        return Some(None);
    };
    if listed.iter().any(|known| known == effort) {
        return Some(Some(effort.to_string()));
    }
    Some(match effort {
        "none" | "minimal" => Some("low".into()),
        "high" | "xhigh" | "max" => Some(highest),
        "" => None,
        other => Some(other.into()),
    })
}

fn apply_service_tier(body: &mut Map<String, Value>, request: &StreamRequest) {
    if request.provider != "openai" || request.openai_request_group.trim() == COMPAT_GROUP {
        return;
    }
    let tier = if request.fast_mode {
        "priority"
    } else {
        request.openai_service_tier.trim()
    };
    if !tier.is_empty() {
        body.entry("service_tier").or_insert_with(|| tier.into());
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Chunk {
    #[serde(rename = "type")]
    kind: Option<String>,
    request_id: Option<String>,
    error: Option<ChunkError>,
    choices: Option<Vec<Choice>>,
    model: Option<String>,
    usage: Option<WireUsage>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChunkError {
    message: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    code: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Choice {
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Value,
    reasoning_details: Value,
    tool_calls: Option<Vec<ToolDelta>>,
    extra_content: Option<ExtraContent>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExtraContent {
    google: Option<GoogleExtra>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GoogleExtra {
    thought: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ToolDelta {
    index: Option<i64>,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FunctionDelta {
    name: Option<String>,
    /// A string fragment, or from some providers an object.
    arguments: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireUsage {
    prompt_tokens: Option<i64>,
    completion_tokens: Option<i64>,
    completion_tokens_details: Option<CompletionDetails>,
    /// DeepSeek reports cache hits at the top level.
    prompt_cache_hit_tokens: Option<i64>,
    prompt_cache_miss_tokens: Option<i64>,
    prompt_tokens_details: Option<PromptDetails>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CompletionDetails {
    reasoning_tokens: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PromptDetails {
    cached_tokens: Option<i64>,
    cache_creation_tokens: Option<i64>,
}

#[derive(Debug, Default)]
struct PendingCall {
    call_id: String,
    name: String,
    arguments: String,
    /// Set once the arguments have arrived as objects.
    object: Option<Value>,
}

impl PendingCall {
    fn merge(&mut self, fragment: Map<String, Value>) {
        let object = self.object.get_or_insert_with(|| {
            // Keep whatever had already arrived as text.
            Value::Object(leading_object(&self.arguments).unwrap_or_default())
        });
        deep_merge(object, Value::Object(fragment));
        self.arguments = go_json::encode_exact(object);
    }
}

/// The first JSON value in `text`, when it is an object or null.
fn leading_object(text: &str) -> Option<Map<String, Value>> {
    match serde_json::Deserializer::from_str(text.trim())
        .into_iter::<Value>()
        .next()?
    {
        Ok(Value::Object(object)) => Some(object),
        Ok(Value::Null) => Some(Map::new()),
        _ => None,
    }
}

fn deep_merge(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                match target.get_mut(&key) {
                    Some(existing) if existing.is_object() && value.is_object() => {
                        deep_merge(existing, value);
                    }
                    _ => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, source) => *target = source,
    }
}

/// Validates finished arguments, repairing the two ways providers break them:
/// repeated drafts of the object, and unescaped Windows paths.
pub(super) fn completed_arguments(name: &str, arguments: &str) -> Result<String, StreamError> {
    let text = arguments.trim();
    if text.is_empty() {
        return Ok("{}".into());
    }
    let is_object =
        |text: &str| serde_json::from_str::<Value>(text).is_ok_and(|value| value.is_object());
    if is_object(text) {
        return Ok(text.to_string());
    }
    let tool = match name.trim() {
        "" => "tool",
        name => name,
    };
    if text == "null" {
        return Err(StreamError::Decode(format!(
            "openai returned non-object tool input for {tool}"
        )));
    }
    let last_draft = text
        .contains("}{")
        .then(|| text.rfind('{'))
        .flatten()
        .map(|at| &text[at..]);
    std::iter::once(text)
        .chain(last_draft)
        .flat_map(|candidate| [candidate.to_string(), repair_escapes(candidate)])
        .find(|candidate| is_object(candidate))
        .ok_or_else(|| {
            StreamError::Decode(format!(
                "openai returned incomplete or malformed tool input for {tool}"
            ))
        })
}

fn repair_escapes(text: &str) -> String {
    let mut output = String::with_capacity(text.len() + 8);
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        output.push(character);
        if character != '\\' {
            continue;
        }
        match characters.peek() {
            Some(&next) if "\"\\/bfnrtu".contains(next) => {
                output.push(next);
                characters.next();
            }
            Some(_) => output.push('\\'),
            None => {}
        }
    }
    output
}

/// Reasoning arrives as a string, a list, or an object wrapping either.
fn reasoning_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(reasoning_text).collect(),
        Value::Object(object) => ["reasoning_content", "content", "text", "summary"]
            .iter()
            .filter_map(|key| object.get(*key))
            .map(reasoning_text)
            .find(|text| !text.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Turns the server-sent events of one response into model events.
///
/// Feed it lines as they arrive, then call [`finish`](Self::finish) when the
/// connection ends.
#[derive(Debug)]
pub struct StreamParser {
    model_call_id: String,
    admission: ToolAdmission,
    calls: BTreeMap<i64, PendingCall>,
    last_call: Option<i64>,
    text_stripper: SpecialTokenStripper,
    argument_stripper: SpecialTokenStripper,
    tags: ThinkTagParser,
    thinking_since: Option<std::time::Instant>,
    usage: Usage,
    finish_reason: String,
    /// A finished turn waits for the usage chunk that follows it.
    turn_pending: bool,
    terminated: bool,
    called_tools: bool,
    done: bool,
    progressed: bool,
    /// Reads tool calls out of the text.
    scanner: Option<XmlToolCallScanner>,
}

impl StreamParser {
    pub fn new(model_call_id: impl Into<String>, admission: ToolAdmission, deepseek: bool) -> Self {
        Self {
            progressed: false,
            scanner: None,
            model_call_id: model_call_id.into(),
            admission,
            calls: BTreeMap::new(),
            last_call: None,
            text_stripper: SpecialTokenStripper::new(deepseek),
            argument_stripper: SpecialTokenStripper::new(deepseek),
            tags: ThinkTagParser::default(),
            thinking_since: None,
            usage: Usage::default(),
            finish_reason: String::new(),
            turn_pending: false,
            terminated: false,
            called_tools: false,
            done: false,
        }
    }

    /// Also reads tool calls written into the text, naming one of `tools`.
    pub fn with_xml_tools(mut self, tools: Vec<String>) -> Self {
        self.scanner = Some(XmlToolCallScanner::new(self.model_call_id.clone(), tools));
        self
    }

    /// Whether the response is complete and nothing more needs reading.
    pub(super) fn is_done(&self) -> bool {
        self.done
    }

    /// Whether tool arguments arrived since the last call; they produce no
    /// event until the call is complete.
    pub(super) fn take_progress(&mut self) -> bool {
        std::mem::take(&mut self.progressed)
    }

    pub fn push_line(&mut self, line: &str) -> Result<Vec<ModelEvent>, StreamError> {
        let mut events = Vec::new();
        let Some(payload) = line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(events);
        };
        if self.done {
            return Ok(events);
        }
        if payload == "[DONE]" {
            self.done = true;
            self.flush_text(&mut events);
            self.flush_scanner(&mut events);
            self.complete_thinking(&mut events);
            self.finish_turn(&mut events);
            return Ok(events);
        }
        let chunk = serde_json::from_str::<Option<Chunk>>(payload)
            .map_err(|e| StreamError::Decode(e.to_string()))?
            .unwrap_or_default();
        if chunk.kind.as_deref().map(str::trim) == Some("error") || chunk.error.is_some() {
            return Err(provider_error(chunk));
        }
        if let Some(usage) = chunk.usage {
            self.record_usage(usage);
        }
        let Some(choice) = chunk.choices.and_then(|c| c.into_iter().next()) else {
            self.flush_text(&mut events);
            self.complete_thinking(&mut events);
            self.finish_turn(&mut events);
            return Ok(events);
        };
        self.delta(choice.delta.unwrap_or_default(), &mut events)?;
        if let Some(reason) = choice.finish_reason {
            self.terminated = true;
            self.flush_text(&mut events);
            self.flush_scanner(&mut events);
            self.complete_thinking(&mut events);
            self.release_calls(&mut events)?;
            self.finish_reason = reason.trim().to_string();
            self.turn_pending = true;
        }
        Ok(events)
    }

    /// Some relays close the stream without any terminal marker; a clean end
    /// counts as a normal stop.
    pub fn finish(mut self) -> Result<Vec<ModelEvent>, StreamError> {
        let mut events = Vec::new();
        self.release_calls(&mut events)?;
        if !self.terminated {
            self.finish_reason = "stop".into();
            self.turn_pending = true;
        }
        let tail = self.text_stripper.flush();
        if !tail.is_empty() {
            for part in self.tags.consume(&tail) {
                self.tagged(part, &mut events);
            }
        }
        self.flush_text(&mut events);
        self.flush_scanner(&mut events);
        self.complete_thinking(&mut events);
        self.finish_turn(&mut events);
        Ok(events)
    }

    fn delta(&mut self, delta: Delta, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        let reasoning_content = delta.reasoning_content.unwrap_or_default();
        let mut content = delta.content.unwrap_or_default();
        let mut reasoning = reasoning_content.clone();
        reasoning.push_str(&reasoning_text(&delta.reasoning));
        reasoning.push_str(&reasoning_text(&delta.reasoning_details));
        let thought = delta
            .extra_content
            .and_then(|extra| extra.google)
            .and_then(|google| google.thought)
            == Some(true);
        if thought {
            reasoning.push_str(&std::mem::take(&mut content));
        }
        let had_reasoning = !reasoning.is_empty();
        self.thinking_delta(reasoning, events);
        // Kimi repeats its thinking as ordinary content.
        let repeated =
            had_reasoning && !reasoning_content.is_empty() && content == reasoning_content;
        if !content.is_empty() && !repeated {
            let stripped = self.text_stripper.feed(&content);
            for part in self.tags.consume(&stripped) {
                self.tagged(part, events);
            }
        }
        let tool_calls = delta.tool_calls.unwrap_or_default();
        if !tool_calls.is_empty() && content.is_empty() && reasoning_content.is_empty() {
            self.flush_text(events);
            self.complete_thinking(events);
        }
        for item in tool_calls {
            self.tool_delta(item)?;
        }
        Ok(())
    }

    fn tool_delta(&mut self, item: ToolDelta) -> Result<(), StreamError> {
        let index = item.index.unwrap_or_default();
        let call = self.calls.entry(index).or_default();
        let id = item.id.unwrap_or_default();
        if !id.trim().is_empty() {
            call.call_id = namespace_tool_call_id(&self.model_call_id, &id);
        }
        let function = item.function.unwrap_or_default();
        let name = function.name.unwrap_or_default();
        if !name.trim().is_empty() {
            call.name = self
                .admission
                .resolve(&name)
                .ok_or_else(|| {
                    StreamError::ToolAdmission(
                        "provider returned tool not advertised for this request".into(),
                    )
                })?
                .to_string();
        }
        let Some(raw) = function.arguments else {
            return Ok(());
        };
        let raw = raw.get().trim();
        self.progressed = true;
        let decode =
            |e: serde_json::Error| StreamError::Decode(format!("openai tool input fragment: {e}"));
        if raw.starts_with('{') {
            let fragment: Map<String, Value> = serde_json::from_str(raw).map_err(decode)?;
            call.merge(fragment);
        } else {
            let piece: Option<String> = serde_json::from_str(raw).map_err(decode)?;
            let piece = piece.unwrap_or_default();
            if call.object.is_some() {
                // Mixed shapes: only whole objects can still be merged.
                if let Some(fragment) = leading_object(&piece).filter(|f| !f.is_empty()) {
                    call.merge(fragment);
                }
            } else {
                call.arguments
                    .push_str(&self.argument_stripper.feed(&piece));
            }
        }
        self.last_call = Some(index);
        Ok(())
    }

    fn release_calls(&mut self, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        // The stripper may still hold the end of the last call's arguments.
        let tail = self.argument_stripper.flush();
        if let Some(call) = self.last_call.and_then(|i| self.calls.get_mut(&i)) {
            call.arguments.push_str(&tail);
        }
        for call in std::mem::take(&mut self.calls).into_values() {
            let arguments = completed_arguments(&call.name, &call.arguments)?;
            self.called_tools = true;
            events.push(ModelEvent::ToolCall {
                call_id: call.call_id.trim().to_string(),
                provider_call_id: String::new(),
                name: call.name.trim().to_string(),
                arguments,
                item_id: String::new(),
                item_status: String::new(),
            });
        }
        Ok(())
    }

    fn tagged(&mut self, part: TaggedPart, events: &mut Vec<ModelEvent>) {
        match part {
            TaggedPart::Text(text) => match &mut self.scanner {
                Some(scanner) => {
                    for event in scanner.feed(&text) {
                        self.scanned(event, events);
                    }
                }
                None => events.push(ModelEvent::TextDelta(text)),
            },
            TaggedPart::Reasoning(text) => self.thinking_delta(text, events),
            TaggedPart::ThinkingCompleted => self.complete_thinking(events),
        }
    }

    /// Not on a chunk without choices: a relay's usage report can arrive in
    /// the middle of a call.
    fn flush_scanner(&mut self, events: &mut Vec<ModelEvent>) {
        if let Some(scanner) = &mut self.scanner {
            for event in scanner.finish() {
                self.scanned(event, events);
            }
        }
    }

    fn scanned(&mut self, event: ScanEvent, events: &mut Vec<ModelEvent>) {
        match event {
            ScanEvent::Text(text) => events.push(ModelEvent::TextDelta(text)),
            ScanEvent::Call {
                call_id,
                name,
                arguments,
            } => {
                self.flush_text(events);
                self.complete_thinking(events);
                self.called_tools = true;
                events.push(ModelEvent::ToolCall {
                    call_id,
                    provider_call_id: String::new(),
                    name,
                    arguments,
                    item_id: String::new(),
                    item_status: String::new(),
                });
            }
        }
    }

    fn thinking_delta(&mut self, text: String, events: &mut Vec<ModelEvent>) {
        if !text.is_empty() {
            self.thinking_since
                .get_or_insert_with(std::time::Instant::now);
            events.push(ModelEvent::ThinkingDelta(text));
        }
    }

    fn flush_text(&mut self, events: &mut Vec<ModelEvent>) {
        if let Some(part) = self.tags.flush() {
            self.tagged(part, events);
        }
    }

    fn complete_thinking(&mut self, events: &mut Vec<ModelEvent>) {
        if let Some(since) = self.thinking_since.take() {
            events.push(ModelEvent::ThinkingCompleted {
                duration_ms: i32::try_from(since.elapsed().as_millis()).unwrap_or(i32::MAX),
                signature: String::new(),
                opaque: false,
                item: None,
            });
        }
    }

    fn finish_turn(&mut self, events: &mut Vec<ModelEvent>) {
        if !std::mem::take(&mut self.turn_pending) {
            return;
        }
        // Relays sometimes report `stop` for a turn that called tools, which
        // would leave them unexecuted.
        let finish_reason = match self.finish_reason.as_str() {
            "" | "stop" if self.called_tools => "tool_calls".to_string(),
            reason => reason.to_string(),
        };
        events.push(ModelEvent::TurnFinished {
            finish_reason,
            usage: self.usage.clone(),
        });
    }

    fn record_usage(&mut self, wire: WireUsage) {
        let usage = &mut self.usage;
        usage.present = true;
        let prompt = wire.prompt_tokens.unwrap_or_default();
        let hit = wire.prompt_cache_hit_tokens.unwrap_or_default();
        let details = wire.prompt_tokens_details;
        let mut cached = 0;
        if hit > 0 {
            usage.cache_read_present = true;
            cached = hit;
        } else if let Some(details) = &details {
            usage.cache_read_present = true;
            cached = details.cached_tokens.unwrap_or_default();
        }
        let mut missed = wire.prompt_cache_miss_tokens.unwrap_or_default().max(0);
        if missed == 0 && cached > 0 && prompt > cached {
            missed = prompt - cached;
        }
        let prompt = prompt.max(0);
        let cached = cached.clamp(0, prompt);
        usage.input_tokens = if missed > 0 { missed } else { prompt - cached };
        usage.output_tokens = wire.completion_tokens.unwrap_or_default().max(0);
        if let Some(completion) = wire.completion_tokens_details {
            usage.reasoning_tokens = completion.reasoning_tokens.unwrap_or_default().max(0);
        }
        usage.cache_read_tokens = cached;
        usage.cache_write_tokens = details
            .and_then(|d| d.cache_creation_tokens)
            .unwrap_or_default()
            .max(0);
        usage.cache_write_present = true;
    }
}

fn provider_error(chunk: Chunk) -> StreamError {
    let mut message = "openai chat stream error".to_string();
    if let Some(error) = chunk.error {
        let labelled: Vec<String> = [
            ("type", error.kind),
            ("code", error.code),
            ("request_id", chunk.request_id),
        ]
        .into_iter()
        .filter_map(|(label, value)| {
            let value = value.unwrap_or_default();
            let value = value.trim();
            (!value.is_empty()).then(|| format!("{label}={value}"))
        })
        .collect();
        if !labelled.is_empty() {
            message = format!("{message} {}", labelled.join(" "));
        }
        let detail = error.message.unwrap_or_default();
        if !detail.trim().is_empty() {
            message = format!("{message}: {}", detail.trim());
        }
    }
    StreamError::Provider(message)
}
