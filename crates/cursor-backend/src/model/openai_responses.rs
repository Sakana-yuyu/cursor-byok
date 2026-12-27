//! The OpenAI Responses protocol.
//!
//! Request building and response parsing only; the caller does the I/O.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_core::modelchannel;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::admission::{ToolAdmission, admit_openai};
use super::budget::{self, OutputField};
use super::compatibility::{self, ProviderCompatibility};
use super::go_json;
use super::image;
use super::openai_chat::{
    apply_extra_params, cache_key, completed_arguments, disable_thinking, grok_effort,
    normalize_tool_schemas,
};
use super::think_tags::{TaggedPart, ThinkTagParser};
use super::tool_call_id::{namespace_tool_call_id, provider_tool_call_id, raw_of_legacy_id};
use super::tool_params::{function_name, normalize_parameters};
use super::types::PrepareError;
use super::types::{
    Message, ModelEvent, ReasoningItem, StreamError, StreamRequest, ToolCall, Usage,
};

/// The URL a streaming request is sent to.
pub fn endpoint_url(base_url: &str) -> String {
    modelchannel::resolve_transport_plan(json!({
        "Provider": "openai",
        "BaseURL": base_url,
        "ProtocolMode": "fixed",
        "ProtocolGroup": "responses",
        "OpenAIEndpoint": "/v1/responses",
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
    /// Passed on to the [`StreamParser`].
    pub allow_eof_fallback: bool,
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
    let mut body = request_body(request, model, cache_key_limit)?;
    disable_thinking(&mut body, request, &policy, model, true);
    default_to_serial_tools(&mut body, model);
    let explicit_cache_key = apply_extra_params(&mut body, request)?;
    normalize_function_tools(&mut body);
    apply_compatibility(&mut body, &policy, model, explicit_cache_key);
    let admission =
        admit_openai(&mut body, &source_names(&request.tools)).map_err(|e| e.to_string())?;
    budget::apply(request, &mut body, OutputField::Responses)?;
    Ok(PreparedRequest {
        body: go_json::encode(&Value::Object(body)),
        admission,
        allow_eof_fallback: policy.allow_responses_eof_fallback,
    })
}

/// Responses tool names allow only `a-zA-Z0-9_-`.
fn sanitize_name(name: &str) -> String {
    let mut sanitized = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            sanitized.push(character);
        } else if !sanitized.is_empty() && !sanitized.ends_with('_') {
            sanitized.push('_');
        }
    }
    let sanitized = sanitized.trim_end_matches('_');
    match (name.is_empty(), sanitized.is_empty()) {
        (true, _) => String::new(),
        (false, true) => "tool".into(),
        (false, false) => sanitized.into(),
    }
}

/// Sanitized names back to the names the tools were requested under.
fn source_names(tools: &[String]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for raw in tools {
        if let Ok(Value::Object(tool)) = serde_json::from_str(raw) {
            let shape = tool
                .get("function")
                .and_then(Value::as_object)
                .unwrap_or(&tool);
            let name = function_name(shape);
            if !name.is_empty() {
                names
                    .entry(sanitize_name(name))
                    .or_insert_with(|| name.to_string());
            }
        }
    }
    names
}

fn request_body(
    request: &StreamRequest,
    model: &str,
    cache_key_limit: Option<usize>,
) -> Result<Map<String, Value>, String> {
    let (instructions, input) = input_items(&request.messages)?;
    let mut body = Map::new();
    let mut set = |key: &str, value: Value| body.insert(key.to_string(), value);
    set("model", model.into());
    set(
        "input",
        if request.messages.is_empty() {
            Value::Null
        } else {
            input.into()
        },
    );
    set("stream", true.into());
    set("store", false.into());
    if !instructions.is_empty() {
        set("instructions", instructions.into());
    }
    if !model.to_lowercase().contains("gpt") && request.max_tokens != 0 {
        set("max_output_tokens", request.max_tokens.into());
    }
    if let Some(key) = cache_key(&request.conversation_id, cache_key_limit) {
        set("prompt_cache_key", key.into());
    }
    let effort = request.reasoning_effort.trim();
    if !effort.is_empty() {
        set(
            "reasoning",
            json!({ "effort": effort, "summary": "detailed" }),
        );
        set("include", json!(["reasoning.encrypted_content"]));
    }
    if !request.tools.is_empty() {
        let mut tools = request
            .tools
            .iter()
            .map(|raw| function_tool(raw))
            .collect::<Result<Vec<_>, _>>()?;
        if wants_image_generation(&request.messages, &tools) {
            tools.push(json!({ "type": "image_generation" }));
        }
        body.insert("tools".into(), tools.into());
    }
    Ok(body)
}

/// Converts a descriptor to the flat shape Responses uses.
fn function_tool(raw: &str) -> Result<Value, String> {
    let descriptor: Option<Map<String, Value>> = serde_json::from_str(raw)
        .map_err(|e| format!("decode openai responses tool descriptor failed: {e}"))?;
    let descriptor = descriptor.unwrap_or_default();
    let source = descriptor
        .get("function")
        .and_then(Value::as_object)
        .unwrap_or(&descriptor);
    let name = function_name(source);
    if name.is_empty() {
        return Err("openai responses tool descriptor name is required".into());
    }
    let mut tool = Map::new();
    tool.insert("type".into(), "function".into());
    tool.insert("name".into(), sanitize_name(name).into());
    if let Some(description) = source.get("description").and_then(Value::as_str)
        && !description.trim().is_empty()
    {
        tool.insert("description".into(), description.trim().into());
    }
    // A value that is not an object is left for `normalize_function_tools`,
    // which replaces it without adding `required`.
    match source.get("parameters").filter(|value| !value.is_null()) {
        Some(parameters) => {
            tool.insert("parameters".into(), parameters.clone());
            if parameters.is_object() {
                normalize_parameters(&mut tool);
            }
        }
        None => normalize_parameters(&mut tool),
    }
    if let Some(strict) = source.get("strict").or_else(|| descriptor.get("strict")) {
        tool.insert("strict".into(), strict.clone());
    }
    Ok(tool.into())
}

/// Offers the hosted image tool only when the latest request asks to make an
/// image: accounts without that permission reject the whole request.
fn wants_image_generation(messages: &[Message], tools: &[Value]) -> bool {
    let offered = tools.iter().any(|tool| {
        matches!(
            tool["name"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .as_str(),
            "generateimage" | "generate_image" | "image2" | "image_generation" | "imagegen"
        )
    });
    let users = || {
        messages
            .iter()
            .rev()
            .filter(|message| message.role.trim().eq_ignore_ascii_case("user"))
    };
    // A message with an attached image is asking about it.
    let attached = users()
        .next()
        .is_some_and(|m| m.content_parts.iter().any(|p| p.kind() == "image"));
    if !offered || attached {
        return false;
    }
    let request = users()
        .find_map(|message| {
            let text = plain_text(message);
            let tagged = between_tags(&text, "current_user_request")
                .or_else(|| between_tags(&text, "user_query"))
                .unwrap_or(text.trim());
            (!tagged.is_empty()).then(|| tagged.to_lowercase())
        })
        .unwrap_or_default();
    const VERBS: [&str; 10] = [
        "生成", "创建", "创作", "绘制", "画", "generate", "create", "draw", "render", "make",
    ];
    const MORE_VERBS: [&str; 2] = ["design", "produce"];
    const NOUNS: [&str; 19] = [
        "图片",
        "图像",
        "照片",
        "相片",
        "人像",
        "头像",
        "插画",
        "海报",
        "壁纸",
        "封面",
        "摄影",
        "image",
        "picture",
        "photo",
        "portrait",
        "illustration",
        "poster",
        "wallpaper",
        "cover",
    ];
    VERBS
        .iter()
        .chain(&MORE_VERBS)
        .any(|verb| request.contains(verb))
        && NOUNS
            .iter()
            .chain(&["photorealistic"])
            .any(|noun| request.contains(noun))
}

/// The text of the last `<tag>` in `text`, if it is closed and not empty.
fn between_tags<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let rest = &text[text.rfind(&open)? + open.len()..];
    let inner = rest[..rest.find(&format!("</{tag}>"))?].trim();
    (!inner.is_empty()).then_some(inner)
}

/// The content, or the text parts when there is none.
fn plain_text(message: &Message) -> String {
    if !message.content.trim().is_empty() {
        return message.content.clone();
    }
    message
        .content_parts
        .iter()
        .filter(|p| p.kind() == "text" && !p.text.trim().is_empty())
        .map(|p| p.text.as_str())
        .collect()
}

/// The call ID the provider knows: ours carry a namespace it never saw.
fn provider_call_id(id: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        return String::new();
    }
    if let Some(raw) = raw_of_legacy_id(id) {
        return raw.to_string();
    }
    if let Some(raw) = id
        .strip_prefix("tc_")
        .and_then(|rest| rest.split_once('_'))
        .map(|(_, raw)| raw.trim())
        .filter(|raw| !raw.is_empty())
    {
        return raw.to_string();
    }
    provider_tool_call_id(id)
}

fn call_id_of(call: &ToolCall) -> String {
    match call.openai_responses_call_id.trim() {
        "" => provider_call_id(&call.id),
        id => id.to_string(),
    }
}

fn input_items(messages: &[Message]) -> Result<(String, Vec<Value>), String> {
    let mut instructions = Vec::new();
    let mut items = Vec::new();
    let mut call_ids: HashMap<&str, String> = HashMap::new();
    // Parallel calls repeat their reasoning; it is replayed once.
    let mut replayed: Option<(&str, &str, &str, &Value)> = None;
    for message in messages {
        let role = message.role.trim();
        if role == "system" {
            let text = plain_text(message);
            if !text.trim().is_empty() {
                instructions.push(text.trim().to_string());
            }
            replayed = None;
            continue;
        }
        let tool_call_id = message.tool_call_id.trim();
        if role == "tool" && !tool_call_id.is_empty() {
            let call_id = call_ids
                .get(tool_call_id)
                .cloned()
                .unwrap_or_else(|| provider_call_id(tool_call_id));
            items.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": plain_text(message),
            }));
            replayed = None;
            continue;
        }
        if role != "assistant" {
            replayed = None;
        }
        let signature = message.reasoning_signature.trim();
        if role == "assistant"
            && !signature.is_empty()
            && message.reasoning_signature_source.trim() == "openai_responses"
        {
            let id = message.openai_responses_reasoning_id.trim();
            let status = message.openai_responses_reasoning_status.trim();
            let summary = &message.openai_responses_reasoning_summary;
            let key = (signature, id, status, summary);
            if replayed != Some(key) {
                let mut item = json!({
                    "type": "reasoning",
                    "encrypted_content": signature,
                    "summary": if summary.is_null() { json!([]) } else { summary.clone() },
                });
                if !id.is_empty() {
                    item["id"] = id.into();
                }
                if !status.is_empty() {
                    item["status"] = status.into();
                }
                items.push(item);
                replayed = Some(key);
            }
        }
        if !message.content.trim().is_empty() || !message.content_parts.is_empty() {
            let content = content_items(message, role == "assistant")?;
            if !content.is_empty() {
                let role = if role == "assistant" {
                    "assistant"
                } else {
                    "user"
                };
                items.push(json!({ "role": role, "content": content }));
            }
        }
        if role != "assistant" {
            continue;
        }
        for call in &message.tool_calls {
            let name = call.function.name.trim();
            if name.is_empty() {
                continue;
            }
            let mut call_id = call_id_of(call);
            if call_id.is_empty() {
                call_id = provider_call_id(name);
            }
            if !call.id.trim().is_empty() {
                call_ids.insert(call.id.trim(), call_id.clone());
            }
            let status = match call.openai_responses_status.trim() {
                "" => "completed",
                status => status,
            };
            let mut item = json!({
                "type": "function_call",
                "call_id": call_id,
                "name": sanitize_name(name),
                "arguments": call.function.arguments,
                "status": status,
            });
            if !call.openai_responses_id.trim().is_empty() {
                item["id"] = call.openai_responses_id.trim().into();
            }
            items.push(item);
        }
    }
    Ok((instructions.join("\n\n"), items))
}

fn content_items(message: &Message, assistant: bool) -> Result<Vec<Value>, String> {
    let text_type = if assistant {
        "output_text"
    } else {
        "input_text"
    };
    let text = |text: &str| json!({ "type": text_type, "text": text });
    if !message.content_parts.iter().any(|p| p.kind() == "image") {
        let joined = plain_text(message);
        return Ok(if joined.is_empty() {
            Vec::new()
        } else {
            vec![text(&joined)]
        });
    }
    let mut items = Vec::new();
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" if part.text.is_empty() => {}
            "text" => items.push(text(&part.text)),
            "image" => {
                let (data, media_type) = image::resolve(part.image.as_ref())?;
                items.push(json!({
                    "type": "input_image",
                    "image_url": format!("data:{media_type};base64,{}", STANDARD.encode(data)),
                    "detail": "auto",
                }));
            }
            _ => {
                return Err(format!(
                    "unsupported openai responses content part type: {}",
                    part.part_type.trim()
                ));
            }
        }
    }
    Ok(items)
}

/// Some gpt-5.6 responses carry broken arguments when calls run in parallel.
fn default_to_serial_tools(body: &mut Map<String, Value>, model: &str) {
    let has_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    if has_tools && model.to_lowercase().contains("gpt-5.6") {
        body.entry("parallel_tool_calls").or_insert(false.into());
    }
}

fn normalize_function_tools(body: &mut Map<String, Value>) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
        if tool.get("type").and_then(Value::as_str).map(str::trim) == Some("function") {
            normalize_parameters(tool);
        }
    }
}

fn apply_compatibility(
    body: &mut Map<String, Value>,
    policy: &ProviderCompatibility,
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
    if policy.kind != "xai" {
        return;
    }
    for key in [
        "prompt_cache_retention",
        "safety_identifier",
        "reasoning_effort",
    ] {
        body.remove(key);
    }
    body.remove("external_web_access");
    body.values_mut()
        .for_each(|value| remove_everywhere(value, "external_web_access"));
    if policy.drop_grok_sampling {
        for key in ["presence_penalty", "frequency_penalty", "stop"] {
            body.remove(key);
        }
    }
    let effort = body
        .get("reasoning")
        .and_then(|reasoning| reasoning["effort"].as_str());
    if let Some(effort) = effort {
        match grok_effort(model, &effort.trim().to_lowercase()) {
            Some(Some(effort)) => body["reasoning"]["effort"] = effort.into(),
            Some(None) => {
                body.remove("reasoning");
            }
            None => {}
        }
    }
    filter_hosted_tools(body);
}

fn remove_everywhere(value: &mut Value, key: &str) {
    match value {
        Value::Object(object) => {
            object.remove(key);
            object
                .values_mut()
                .for_each(|child| remove_everywhere(child, key));
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|child| remove_everywhere(child, key)),
        _ => {}
    }
}

/// xAI accepts only these tool types.
fn filter_hosted_tools(body: &mut Map<String, Value>) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    tools.retain(|tool| {
        matches!(
            tool["type"].as_str().map(str::trim),
            Some(
                "function"
                    | "web_search"
                    | "x_search"
                    | "image_generation"
                    | "collections_search"
                    | "file_search"
                    | "code_execution"
                    | "code_interpreter"
                    | "mcp"
                    | "shell"
            )
        )
    });
    if tools.is_empty() {
        body.remove("tools");
        body.remove("tool_choice");
        return;
    }
    let valid = match body.get("tool_choice") {
        None | Some(Value::Null) => true,
        Some(Value::String(choice)) => {
            matches!(choice.trim(), "" | "auto" | "none" | "required")
        }
        Some(Value::Object(choice)) => {
            let shape = choice
                .get("function")
                .and_then(Value::as_object)
                .unwrap_or(choice);
            let name = function_name(shape);
            choice.get("type").and_then(Value::as_str).map(str::trim) == Some("function")
                && !name.is_empty()
                && body["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .any(|tool| function_name(tool) == name)
        }
        Some(_) => false,
    };
    if !valid {
        body.remove("tool_choice");
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Event {
    #[serde(rename = "type")]
    kind: Option<String>,
    request_id: Option<String>,
    message: Option<String>,
    code: Option<String>,
    delta: Option<String>,
    arguments: Option<String>,
    partial_image_b64: Option<String>,
    output_index: Option<i64>,
    summary_index: Option<i64>,
    item_id: Option<String>,
    item: Option<Item>,
    response: Option<Response>,
    error: Option<WireError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Item {
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
    encrypted_content: Option<String>,
    summary: Value,
    content: Option<Vec<OutputContent>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OutputContent {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Response {
    id: Option<String>,
    model: Option<String>,
    status: Option<String>,
    output: Option<Vec<Item>>,
    output_text: Option<String>,
    usage: Option<WireUsage>,
    incomplete_details: Option<IncompleteDetails>,
    error: Option<WireError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IncompleteDetails {
    reason: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireError {
    message: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    code: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireUsage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    input_tokens_details: Option<InputDetails>,
    output_tokens_details: Option<OutputDetails>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InputDetails {
    cached_tokens: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OutputDetails {
    reasoning_tokens: Option<i64>,
}

#[derive(Debug, Default)]
struct FunctionCall {
    call_id: String,
    name: String,
    arguments: String,
    item_id: String,
    provider_call_id: String,
    status: String,
}

#[derive(Debug, Default)]
struct ImageGeneration {
    call_id: String,
    data: String,
    item_id: String,
    status: String,
}

/// The first of `values` that is not blank, trimmed.
fn first_filled<'a>(values: impl IntoIterator<Item = &'a str>) -> &'a str {
    values
        .into_iter()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn text_of(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or_default().trim()
}

/// Items are keyed by ID, or by position when they have none.
fn item_key(item_id: &str, output_index: i64) -> String {
    match item_id.trim() {
        "" => format!("output:{output_index}"),
        id => id.to_string(),
    }
}

fn summary_texts(summary: &Value) -> Vec<String> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        text: Option<String>,
    }
    Vec::<Entry>::deserialize(summary)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.text)
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .collect()
}

/// Turns the server-sent events of one response into model events.
///
/// Feed it lines as they arrive, then call [`finish`](Self::finish) when the
/// connection ends.
#[derive(Debug)]
pub struct StreamParser {
    model_call_id: String,
    admission: ToolAdmission,
    allow_eof_fallback: bool,
    calls: BTreeMap<String, FunctionCall>,
    images: BTreeMap<String, ImageGeneration>,
    completed: HashSet<String>,
    completed_images: HashSet<String>,
    tags: ThinkTagParser,
    thinking_since: Option<Instant>,
    signature: String,
    summaries: HashMap<String, String>,
    summary_started: bool,
    usage: Usage,
    finish_reason: String,
    /// `[DONE]` or a terminal event: nothing more is read.
    closed: bool,
    terminated: bool,
    saw_done: bool,
    called_tools: bool,
    emitted_text: bool,
    emitted_reasoning: bool,
    saw_other_output: bool,
    visible: bool,
    progressed: bool,
}

impl StreamParser {
    pub fn new(
        model_call_id: impl Into<String>,
        admission: ToolAdmission,
        allow_eof_fallback: bool,
    ) -> Self {
        Self {
            progressed: false,
            model_call_id: model_call_id.into(),
            admission,
            allow_eof_fallback,
            calls: BTreeMap::new(),
            images: BTreeMap::new(),
            completed: HashSet::new(),
            completed_images: HashSet::new(),
            tags: ThinkTagParser::default(),
            thinking_since: None,
            signature: String::new(),
            summaries: HashMap::new(),
            summary_started: false,
            usage: Usage::default(),
            finish_reason: String::new(),
            closed: false,
            terminated: false,
            saw_done: false,
            called_tools: false,
            emitted_text: false,
            emitted_reasoning: false,
            saw_other_output: false,
            visible: false,
        }
    }

    /// Whether the response is complete and nothing more needs reading.
    pub(super) fn is_done(&self) -> bool {
        self.closed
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
        if self.closed {
            return Ok(events);
        }
        if payload == "[DONE]" {
            // Only proves the transport finished, not the response.
            self.closed = true;
            self.saw_done = true;
            return Ok(events);
        }
        let event = serde_json::from_str::<Option<Event>>(payload)
            .map_err(|e| StreamError::Decode(e.to_string()))?
            .unwrap_or_default();
        self.handle(event, &mut events)?;
        self.visible |= !events.is_empty();
        Ok(events)
    }

    pub fn finish(mut self) -> Result<Vec<ModelEvent>, StreamError> {
        let mut events = Vec::new();
        if self.terminated {
            return Ok(events);
        }
        // Some relays end a plain text answer with only `[DONE]`.
        let plain_text = self.emitted_text
            && !self.emitted_reasoning
            && !self.called_tools
            && !self.saw_other_output
            && self.calls.is_empty()
            && self.images.is_empty();
        if !(self.allow_eof_fallback && self.saw_done && plain_text) {
            return Err(if self.visible {
                StreamError::Interrupted
            } else {
                StreamError::EndedWithoutOutput
            });
        }
        self.finish_reason = "compat_done".into();
        self.flush_text(&mut events);
        self.complete_thinking(&mut events);
        self.finish_turn(&mut events);
        Ok(events)
    }

    fn handle(&mut self, event: Event, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        if let Some(usage) = event.response.as_ref().and_then(|r| r.usage.as_ref()) {
            self.record_usage(usage);
        }
        let index = event.output_index.unwrap_or_default();
        let item_id = event.item_id.as_deref().unwrap_or_default();
        let kind = text_of(&event.kind).to_string();
        match kind.as_str() {
            "response.output_text.delta" => {
                self.answer(event.delta.as_deref().unwrap_or_default(), events);
            }
            "response.output_item.added" | "response.output_item.done" => {
                if let Some(item) = event.item {
                    self.output_item(&item, index, kind.ends_with("done"), events)?;
                }
            }
            "response.function_call_arguments.delta" => {
                self.progressed = true;
                let delta = event.delta.unwrap_or_default();
                self.calls
                    .entry(item_key(item_id, index))
                    .or_default()
                    .arguments
                    .push_str(&delta);
            }
            "response.function_call_arguments.done" => {
                let call = self.calls.entry(item_key(item_id, index)).or_default();
                if call.arguments.is_empty() {
                    call.arguments = event.arguments.unwrap_or_default();
                }
            }
            "response.image_generation_call.partial_image" => {
                let key = item_key(item_id, index);
                let model_call_id = &self.model_call_id;
                let image = self.images.entry(key.clone()).or_default();
                if !item_id.trim().is_empty() {
                    image.item_id = item_id.trim().to_string();
                    image.call_id = namespace_tool_call_id(model_call_id, item_id.trim());
                }
                if image.call_id.trim().is_empty() {
                    image.call_id = namespace_tool_call_id(model_call_id, &key);
                }
                let data = text_of(&event.partial_image_b64);
                if !data.is_empty() {
                    image.data = data.to_string();
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let key = summary_key(item_id, index, event.summary_index.unwrap_or_default());
                self.summary(key, event.delta.unwrap_or_default(), true, events);
            }
            "response.completed" | "response.incomplete" => {
                self.complete_response(event.response, kind == "response.completed", events)?;
            }
            "response.failed" | "error" => return Err(self.failure(event)),
            _ => {}
        }
        Ok(())
    }

    fn answer(&mut self, text: &str, events: &mut Vec<ModelEvent>) {
        for part in self.tags.consume(text) {
            self.tagged(part, events);
        }
    }

    fn tagged(&mut self, part: TaggedPart, events: &mut Vec<ModelEvent>) {
        match part {
            TaggedPart::Text(text) => {
                self.complete_thinking(events);
                self.emitted_text = true;
                events.push(ModelEvent::TextDelta(text));
            }
            TaggedPart::Reasoning(text) => self.thinking_delta(text, events),
            TaggedPart::ThinkingCompleted => self.complete_thinking(events),
        }
    }

    fn thinking_delta(&mut self, text: String, events: &mut Vec<ModelEvent>) {
        if !text.is_empty() {
            self.emitted_reasoning = true;
            self.thinking_since.get_or_insert_with(Instant::now);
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
            self.emitted_reasoning = true;
            events.push(ModelEvent::ThinkingCompleted {
                duration_ms: elapsed_ms(since),
                signature: String::new(),
                opaque: false,
                item: None,
            });
        }
    }

    /// A summary arrives as deltas, as whole snapshots, or both.
    fn summary(
        &mut self,
        key: String,
        text: String,
        incremental: bool,
        events: &mut Vec<ModelEvent>,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let previous = self.summaries.get(&key);
        let exists = previous.is_some();
        let mut forward = match previous {
            Some(previous) if !incremental => match text.strip_prefix(previous.as_str()) {
                Some(rest) => rest.to_string(),
                None => return,
            },
            _ => text.clone(),
        };
        if incremental {
            self.summaries.entry(key).or_default().push_str(&text);
        } else {
            self.summaries.insert(key, text);
        }
        if forward.trim().is_empty() {
            return;
        }
        if !exists && self.summary_started {
            forward.insert(0, '\n');
        }
        self.thinking_delta(forward, events);
        self.summary_started = true;
    }

    fn output_item(
        &mut self,
        item: &Item,
        index: i64,
        done: bool,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), StreamError> {
        let kind = text_of(&item.kind);
        if !kind.is_empty() {
            self.saw_other_output = true;
        }
        match kind {
            // Its signature and full summary only arrive when it is done.
            "reasoning" if done => self.reasoning_item(item, index, events),
            "function_call" => self.function_call_item(item, index, done, events)?,
            "image_generation_call" => {
                if !self.admission.allows_hosted_image() {
                    return Err(StreamError::ToolAdmission(
                        "provider returned hosted image tool not advertised for this request"
                            .into(),
                    ));
                }
                let key = item_key(item.id.as_deref().unwrap_or_default(), index);
                let image = self.images.entry(key.clone()).or_default();
                let id = text_of(&item.id);
                if !id.is_empty() {
                    image.item_id = id.to_string();
                    image.call_id = namespace_tool_call_id(&self.model_call_id, id);
                }
                if !text_of(&item.status).is_empty() {
                    image.status = text_of(&item.status).to_string();
                }
                if image.call_id.trim().is_empty() {
                    image.call_id = namespace_tool_call_id(&self.model_call_id, &key);
                }
                if done && let Some(image) = self.images.remove(&key) {
                    self.release_image(&key, image, events);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn reasoning_item(&mut self, item: &Item, index: i64, events: &mut Vec<ModelEvent>) {
        let id = item.id.as_deref().unwrap_or_default();
        for (position, text) in summary_texts(&item.summary).into_iter().enumerate() {
            let position = i64::try_from(position).unwrap_or_default();
            self.summary(summary_key(id, index, position), text, false, events);
        }
        let signature = text_of(&item.encrypted_content);
        if signature.is_empty() || signature == self.signature {
            return;
        }
        self.signature = signature.to_string();
        events.push(ModelEvent::ThinkingCompleted {
            duration_ms: self.thinking_since.take().map_or(0, elapsed_ms),
            signature: signature.to_string(),
            opaque: false,
            item: Some(ReasoningItem {
                id: id.trim().to_string(),
                status: text_of(&item.status).to_string(),
                summary: item.summary.clone(),
            }),
        });
    }

    fn function_call_item(
        &mut self,
        item: &Item,
        index: i64,
        done: bool,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), StreamError> {
        let id = text_of(&item.id);
        let call_id = text_of(&item.call_id);
        let key = item_key(first_filled([id, call_id]), index);
        let call = self.calls.entry(key.clone()).or_default();
        if !id.is_empty() {
            call.item_id = id.to_string();
        }
        if !text_of(&item.status).is_empty() {
            call.status = text_of(&item.status).to_string();
        }
        if !call_id.is_empty() {
            call.provider_call_id = call_id.to_string();
            call.call_id = namespace_tool_call_id(&self.model_call_id, call_id);
        } else if !id.is_empty() {
            call.call_id = namespace_tool_call_id(&self.model_call_id, id);
        }
        let name = text_of(&item.name);
        if !name.is_empty() {
            call.name = self
                .admission
                .resolve(name)
                .ok_or_else(|| {
                    StreamError::ToolAdmission(
                        "provider returned tool not advertised for this request".into(),
                    )
                })?
                .to_string();
        }
        if call.arguments.is_empty() {
            call.arguments = item.arguments.clone().unwrap_or_default();
        }
        if done && let Some(call) = self.calls.remove(&key) {
            self.release_call(&key, call, events)?;
        }
        Ok(())
    }

    /// The same call is often reported by several events; release it once.
    fn release_call(
        &mut self,
        key: &str,
        call: FunctionCall,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), StreamError> {
        let call_id = call.call_id.trim();
        let completion = first_filled([key, call_id]);
        if self.completed.contains(completion) || self.completed.contains(call_id) {
            return Ok(());
        }
        self.completed.insert(completion.to_string());
        if !call_id.is_empty() {
            self.completed.insert(call_id.to_string());
        }
        let arguments = completed_arguments(&call.name, &call.arguments)?;
        self.called_tools = true;
        events.push(ModelEvent::ToolCall {
            call_id: call_id.to_string(),
            provider_call_id: call.provider_call_id,
            name: call.name.trim().to_string(),
            arguments,
            item_id: call.item_id,
            item_status: call.status,
        });
        Ok(())
    }

    fn release_image(&mut self, key: &str, image: ImageGeneration, events: &mut Vec<ModelEvent>) {
        if image.data.is_empty() {
            return;
        }
        let call_id = image.call_id.trim();
        let completion = first_filled([key, call_id, &image.item_id]);
        if self.completed_images.contains(completion) || self.completed_images.contains(call_id) {
            return;
        }
        self.completed_images.insert(completion.to_string());
        self.completed_images.insert(call_id.to_string());
        self.called_tools = true;
        events.push(ModelEvent::ToolCall {
            call_id: call_id.to_string(),
            provider_call_id: String::new(),
            name: "GenerateImage".into(),
            arguments: go_json::encode(&json!({ "image_data": image.data })),
            item_id: image.item_id,
            item_status: image.status,
        });
    }

    fn complete_response(
        &mut self,
        response: Option<Response>,
        completed: bool,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), StreamError> {
        self.closed = true;
        self.terminated = true;
        // Some relays put the whole answer only in the final envelope.
        if let Some(response) = &response
            && !self.emitted_text
        {
            if !text_of(&response.output_text).is_empty() {
                self.answer(response.output_text.as_deref().unwrap_or_default(), events);
            } else {
                for content in response
                    .output
                    .iter()
                    .flatten()
                    .flat_map(|item| item.content.iter().flatten())
                {
                    if matches!(text_of(&content.kind), "output_text" | "text") {
                        self.answer(content.text.as_deref().unwrap_or_default(), events);
                    }
                }
            }
        }
        self.flush_text(events);
        self.complete_thinking(events);
        if let Some(response) = response {
            for (index, item) in response.output.iter().flatten().enumerate() {
                if completed || text_of(&item.status).eq_ignore_ascii_case("completed") {
                    let index = i64::try_from(index).unwrap_or_default();
                    self.output_item(item, index, true, events)?;
                }
            }
            let reason = response
                .incomplete_details
                .as_ref()
                .map(|details| text_of(&details.reason))
                .unwrap_or_default();
            self.finish_reason = first_filled([reason, text_of(&response.status)]).to_string();
        }
        if completed {
            for (key, call) in std::mem::take(&mut self.calls) {
                self.release_call(&key, call, events)?;
            }
            for (key, image) in std::mem::take(&mut self.images) {
                self.release_image(&key, image, events);
            }
        }
        self.flush_text(events);
        self.complete_thinking(events);
        self.finish_turn(events);
        Ok(())
    }

    fn finish_turn(&mut self, events: &mut Vec<ModelEvent>) {
        let finish_reason = match self.finish_reason.as_str() {
            "" | "completed" if self.called_tools => "tool_calls".to_string(),
            reason => reason.to_string(),
        };
        events.push(ModelEvent::TurnFinished {
            finish_reason,
            usage: self.usage.clone(),
        });
    }

    fn record_usage(&mut self, wire: &WireUsage) {
        let usage = &mut self.usage;
        usage.present = true;
        let prompt = wire.input_tokens.unwrap_or_default().max(0);
        let mut cached = 0;
        if let Some(details) = &wire.input_tokens_details {
            usage.cache_read_present = true;
            cached = details.cached_tokens.unwrap_or_default().clamp(0, prompt);
        }
        usage.input_tokens = prompt - cached;
        usage.output_tokens = wire.output_tokens.unwrap_or_default().max(0);
        if let Some(details) = &wire.output_tokens_details {
            usage.reasoning_tokens = details.reasoning_tokens.unwrap_or_default().max(0);
        }
        usage.cache_read_tokens = cached;
        usage.cache_write_tokens = 0;
        usage.cache_write_present = true;
    }

    fn failure(&self, event: Event) -> StreamError {
        let response = event.response.unwrap_or_default();
        let errors = [response.error.as_ref(), event.error.as_ref()];
        let pick = |field: fn(&WireError) -> &Option<String>| {
            first_filled(errors.into_iter().flatten().map(|e| text_of(field(e))))
        };
        let kind = pick(|e| &e.kind);
        let code = first_filled([pick(|e| &e.code), text_of(&event.code)]);
        let detail = first_filled([pick(|e| &e.message), text_of(&event.message)]);
        let labelled: Vec<String> = [
            ("type", kind),
            ("code", code),
            ("request_id", text_of(&event.request_id)),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(label, value)| format!("{label}={value}"))
        .collect();
        let message = if !detail.is_empty() {
            let labels = match labelled.join(" ") {
                empty if empty.is_empty() => "provider_error".to_string(),
                labels => labels,
            };
            format!("openai responses stream error {labels}: {detail}")
        } else {
            let mut details = Vec::new();
            let event_type = text_of(&event.kind);
            if !event_type.is_empty() {
                details.push(format!("event_type={event_type}"));
            }
            details.extend(labelled);
            for (label, value) in [
                ("response_id", text_of(&response.id)),
                ("status", text_of(&response.status)),
                (
                    "reason",
                    response
                        .incomplete_details
                        .as_ref()
                        .map(|d| text_of(&d.reason))
                        .unwrap_or_default(),
                ),
            ] {
                if !value.is_empty() {
                    details.push(format!("{label}={value}"));
                }
            }
            if details.is_empty() {
                "openai responses stream failed without error details".into()
            } else {
                format!("openai responses stream failed {}", details.join(" "))
            }
        };
        if self.visible {
            StreamError::InterruptedByProvider(message)
        } else {
            StreamError::Provider(message)
        }
    }
}

fn summary_key(item_id: &str, output_index: i64, summary_index: i64) -> String {
    format!(
        "{}:summary:{summary_index}",
        item_key(item_id, output_index)
    )
}

fn elapsed_ms(since: Instant) -> i32 {
    i32::try_from(since.elapsed().as_millis()).unwrap_or(i32::MAX)
}
