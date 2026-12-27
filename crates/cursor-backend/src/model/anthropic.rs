//! Anthropic's Messages protocol.
//!
//! Request building and response parsing only; the caller does the I/O.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_core::{modelchannel, modelcontext};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::admission::{ToolAdmission, admit_anthropic};
use super::budget::{self, OutputField};
use super::compatibility;
use super::go_json;
use super::image;
use super::think_tags::{TaggedPart, ThinkTagParser};
use super::tool_call_id::{namespace_tool_call_id, provider_tool_call_id};
use super::tool_params::normalize_required;
use super::tool_schema::{self, SchemaPolicy};
use super::types::PrepareError;
use super::types::{Message, ModelEvent, StreamError, StreamRequest, Usage};

const BILLING_HEADER: &str =
    "x-anthropic-billing-header: cc_version=2.1.179.61a; cc_entrypoint=cli; cch=37703;";
const DEFAULT_MAX_TOKENS: i64 = 65536;
const PROTECTED_EXTRA_PARAMS: [&str; 8] = [
    "model",
    "stream",
    "system",
    "messages",
    "tools",
    "max_tokens",
    "thinking",
    "output_config",
];

/// The URL a streaming request is sent to.
pub fn endpoint_url(base_url: &str) -> String {
    modelchannel::resolve_transport_plan(json!({
        "Provider": "anthropic",
        "BaseURL": base_url,
        "ProtocolMode": "fixed",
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
}

/// Builds the request body and records which tools it offers.
pub fn prepare(request: &StreamRequest) -> Result<PreparedRequest, PrepareError> {
    let base_url = request.base_url.trim().trim_end_matches('/');
    let model = request.upstream_model();
    let mut body = request_body(request, base_url)?;
    apply_thinking(&mut body, request);
    apply_extra_params(&mut body, request)?;
    apply_provider_quirks(&mut body, base_url, model);
    normalize_tool_schemas(&mut body);
    if compatibility::classify(base_url, model, "").strip_private_fields {
        compatibility::strip_private_fields(&mut body);
    }
    let admission = admit_anthropic(&mut body).map_err(|e| e.to_string())?;
    if let Some(body) = body.as_object_mut() {
        budget::apply(request, body, OutputField::Anthropic)?;
    }
    Ok(PreparedRequest {
        body: go_json::encode(&body),
        admission,
    })
}

struct Turn {
    role: &'static str,
    content: Vec<Value>,
}

fn request_body(request: &StreamRequest, base_url: &str) -> Result<Value, String> {
    let disabled = thinking_disabled(request);
    // A disabled request still counts as configured, so its history keeps the
    // signed thinking blocks.
    let thinking = disabled || !request.anthropic_thinking_effort.trim().is_empty();
    let stable = stable_turn_count(&request.messages, request.stable_message_count, thinking);
    let (system, mut turns) = normalize_messages(&request.messages, thinking)?;
    // Relays in front of the official API tend to drop images that are not in
    // the last user turn.
    let base = base_url.to_lowercase();
    if !base.is_empty() && !base.contains("api.anthropic.com") {
        relocate_images(&mut turns);
    }

    let mut tools = tool_entries(&request.tools)?;
    if let Some(last) = tools.last_mut() {
        mark_cached(last);
    }
    let mut system_blocks = vec![json!({ "type": "text", "text": BILLING_HEADER })];
    if !system.is_empty() {
        system_blocks.push(json!({ "type": "text", "text": system.join("\n\n") }));
    }
    if let Some(last) = system_blocks.last_mut() {
        mark_cached(last);
    }
    if stable > 0 {
        mark_turn_cached(&mut turns, stable);
    }
    let count = turns.len();
    mark_turn_cached(&mut turns, count);

    let messages: Vec<Value> = turns
        .into_iter()
        .map(|turn| json!({ "role": turn.role, "content": turn.content }))
        .collect();
    let max_tokens = [request.anthropic_max_tokens, request.max_tokens]
        .into_iter()
        .find(|&limit| limit > 0)
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let mut body = json!({
        "model": request.upstream_model(),
        "messages": messages,
        "stream": true,
        "max_tokens": max_tokens,
        "system": system_blocks,
    });
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    Ok(body)
}

fn mark_cached(block: &mut Value) {
    block["cache_control"] = json!({ "type": "ephemeral" });
}

/// Marks the last block worth caching at or before the `count`th turn.
fn mark_turn_cached(turns: &mut [Turn], count: usize) {
    let count = count.min(turns.len());
    let block = turns[..count]
        .iter_mut()
        .rev()
        .flat_map(|turn| turn.content.iter_mut().rev())
        .find(|block| is_cacheable(block));
    if let Some(block) = block {
        mark_cached(block);
    }
}

fn is_cacheable(block: &Value) -> bool {
    let filled = |key: &str| block[key].as_str().is_some_and(|v| !v.trim().is_empty());
    match block["type"].as_str() {
        Some("text") => filled("text"),
        Some("tool_result") => filled("content"),
        Some("tool_use") => filled("id") && filled("name"),
        _ => false,
    }
}

/// How many provider turns the replayed, unchanging history turns into.
fn stable_turn_count(messages: &[Message], stable: i64, thinking: bool) -> usize {
    let stable = usize::try_from(stable).unwrap_or_default();
    let replayed: Vec<Message> = messages
        .iter()
        .filter(|message| message.role.trim() != "system")
        .take(stable)
        .cloned()
        .collect();
    normalize_messages(&replayed, thinking).map_or(0, |(_, turns)| turns.len())
}

/// Splits history into system text and alternating provider turns.
fn normalize_messages(
    messages: &[Message],
    thinking: bool,
) -> Result<(Vec<String>, Vec<Turn>), String> {
    let mut system = Vec::new();
    let mut turns: Vec<Turn> = Vec::new();
    let mut results = Vec::new();
    for message in messages {
        let role = match message.role.trim() {
            "system" => {
                if message.content_parts.iter().any(|p| p.kind() == "image") {
                    return Err("anthropic system message does not support image content".into());
                }
                let mut content = message.content.clone();
                if content.trim().is_empty() {
                    content = message
                        .content_parts
                        .iter()
                        .filter(|p| p.kind() == "text" && !p.text.trim().is_empty())
                        .map(|p| p.text.as_str())
                        .collect();
                }
                if !content.trim().is_empty() {
                    system.push(content);
                }
                continue;
            }
            "tool" => {
                let id = provider_tool_call_id(&message.tool_call_id);
                if id.is_empty() {
                    return Err("anthropic tool message requires tool_call_id".into());
                }
                results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": message.content,
                }));
                continue;
            }
            "user" => "user",
            "assistant" => "assistant",
            _ => "",
        };
        flush_results(&mut turns, &mut results);
        if role.is_empty() {
            if !message.content.trim().is_empty() {
                turns.push(Turn {
                    role: "user",
                    content: vec![json!({ "type": "text", "text": message.content })],
                });
            }
            continue;
        }

        let mut blocks = content_blocks(message)?;
        let mut thought = None;
        if thinking && role == "assistant" && !message.reasoning_content.trim().is_empty() {
            // The official API rejects a replayed thinking block without its
            // own signature, so an unsigned one is left out entirely.
            let signature = signature(message);
            if !signature.is_empty() {
                blocks.insert(
                    0,
                    json!({
                        "type": "thinking",
                        "thinking": message.reasoning_content,
                        "signature": signature,
                    }),
                );
                thought = Some(signature);
            }
        }
        if role == "assistant" {
            for call in &message.tool_calls {
                let arguments = call.function.arguments.trim();
                let input: Value = if arguments.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(arguments)
                        .map_err(|e| format!("decode anthropic tool input failed: {e}"))?
                };
                blocks.push(json!({
                    "type": "tool_use",
                    "id": provider_tool_call_id(&call.id),
                    "name": call.function.name.trim(),
                    "input": input,
                }));
            }
        }
        if blocks.is_empty() {
            continue;
        }

        // Parallel calls are stored one per message, each repeating the same
        // thinking; the provider wants them in the turn that thought.
        if let Some(signature) = thought
            && !message.tool_calls.is_empty()
            && message.content.trim().is_empty()
            && message.content_parts.is_empty()
            && let Some(last) = turns.last_mut()
            && last.role == "assistant"
            && last.content.first().is_some_and(|first| {
                let field = |key: &str| first[key].as_str().unwrap_or_default().trim();
                field("type") == "thinking"
                    && field("thinking") == message.reasoning_content.trim()
                    && field("signature") == signature
            })
        {
            last.content.extend(blocks.drain(1..));
            if blocks.len() == 1 {
                continue;
            }
        }
        turns.push(Turn {
            role,
            content: blocks,
        });
    }
    flush_results(&mut turns, &mut results);
    Ok((system, turns))
}

fn flush_results(turns: &mut Vec<Turn>, results: &mut Vec<Value>) {
    if !results.is_empty() {
        turns.push(Turn {
            role: "user",
            content: std::mem::take(results),
        });
    }
}

fn signature(message: &Message) -> &str {
    match message.reasoning_signature_source.trim() {
        "" | "anthropic" => message.reasoning_signature.trim(),
        _ => "",
    }
}

fn content_blocks(message: &Message) -> Result<Vec<Value>, String> {
    let text = |text: &str| json!({ "type": "text", "text": text });
    let mut blocks = Vec::new();
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" if part.text.is_empty() => {}
            "text" => blocks.push(text(&part.text)),
            "image" => {
                let (data, media_type) = image::resolve(part.image.as_ref())?;
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": STANDARD.encode(data),
                    },
                }));
            }
            _ => {
                return Err(format!(
                    "unsupported anthropic content part type: {}",
                    part.part_type.trim()
                ));
            }
        }
    }
    if blocks.is_empty() && !message.content.trim().is_empty() {
        blocks.push(text(&message.content));
    }
    Ok(blocks)
}

/// Moves every image to the end of the last user turn.
fn relocate_images(turns: &mut Vec<Turn>) {
    let Some(last) = turns.iter().rposition(|turn| turn.role == "user") else {
        return;
    };
    let mut moved = Vec::new();
    for (index, turn) in turns.iter_mut().enumerate() {
        if index != last && turn.role == "user" {
            turn.content.retain(|block| {
                let image = block["type"] == "image";
                if image {
                    moved.push(block.clone());
                }
                !image
            });
        }
    }
    if moved.is_empty() {
        return;
    }
    turns[last].content.extend(moved);
    turns.retain(|turn| turn.role != "user" || !turn.content.is_empty());
}

fn tool_entries(tools: &[String]) -> Result<Vec<Value>, String> {
    let decode = |detail: &str| format!("decode anthropic tool: {detail}");
    let text = |function: &Map<String, Value>, key: &str| match function.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(value)) => Ok(value.trim().to_string()),
        Some(_) => Err(decode(key)),
    };
    tools
        .iter()
        .map(|raw| {
            let tool: Option<Map<String, Value>> =
                serde_json::from_str(raw).map_err(|e| decode(&e.to_string()))?;
            let mut function = match tool.and_then(|mut tool| tool.remove("function")) {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(function)) => function,
                Some(_) => return Err(decode("function")),
            };
            let mut schema = match function.remove("parameters") {
                None | Some(Value::Null) => json!({ "type": "object", "properties": {} }),
                Some(schema @ Value::Object(_)) => schema,
                Some(_) => return Err(decode("parameters")),
            };
            if let Value::Object(schema) = &mut schema {
                normalize_required(schema);
            }
            let mut entry = json!({ "name": text(&function, "name")?, "input_schema": schema });
            let description = text(&function, "description")?;
            if !description.is_empty() {
                entry["description"] = description.into();
            }
            Ok(entry)
        })
        .collect()
}

fn thinking_disabled(request: &StreamRequest) -> bool {
    modelcontext::normalize_standard_thinking_effort(&request.thinking_effort) == "disabled"
}

fn apply_thinking(body: &mut Value, request: &StreamRequest) {
    if thinking_disabled(request) {
        body["thinking"] = json!({ "type": "disabled" });
        return;
    }
    let effort = request.anthropic_thinking_effort.trim().to_lowercase();
    if effort.is_empty() {
        return;
    }
    let effort = match effort.as_str() {
        "low" | "medium" | "high" | "xhigh" | "max" => effort.as_str(),
        _ => "xhigh",
    };
    body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    body["output_config"] = json!({ "effort": effort });
}

/// User-supplied extra fields, which may not replace what the adapter owns.
fn apply_extra_params(body: &mut Value, request: &StreamRequest) -> Result<(), String> {
    if !request.anthropic_extra_params_enabled {
        return Ok(());
    }
    let text = request.anthropic_extra_params_json.trim();
    if text.is_empty() {
        return Err("anthropic extra params json is empty".into());
    }
    let extra: Map<String, Value> = serde_json::from_str(text)
        .map_err(|e| format!("anthropic extra params json must be an object: {e}"))?;
    for (key, value) in extra {
        let name = key.trim();
        if !name.is_empty() && !PROTECTED_EXTRA_PARAMS.contains(&name.to_lowercase().as_str()) {
            body[name] = value;
        }
    }
    Ok(())
}

fn apply_provider_quirks(body: &mut Value, base_url: &str, model_id: &str) {
    let base = base_url.to_lowercase();
    let disabled = body["thinking"]["type"] == "disabled";
    if disabled
        && (base.contains("deepseek") || model_id.to_lowercase().contains("deepseek"))
        && let Some(body) = body.as_object_mut()
    {
        body.remove("output_config");
        body.remove("reasoning_effort");
    }
    // Zhipu rejects a disabled request for models that always think.
    let zhipu = ["bigmodel", "z.ai", "zhipu"]
        .iter()
        .any(|host| base.contains(host));
    if disabled && zhipu && glm_always_thinks(model_id) {
        body["thinking"] = json!({ "type": "enabled" });
    }
    if base.contains("githubcopilot") {
        strip_thinking_blocks(body);
    }
}

/// GLM 5.3 and later.
fn glm_always_thinks(model_id: &str) -> bool {
    let model = model_id.trim().to_lowercase();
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
    let rest = &version[end..];
    let minor = rest
        .strip_prefix(['.', '-'])
        .and_then(|rest| digits(rest).0)
        .unwrap_or_default();
    major > 5 || (major == 5 && minor >= 3)
}

fn strip_thinking_blocks(value: &mut Value) {
    let is_thinking = |value: &Value| {
        matches!(
            value["type"].as_str().map(str::trim),
            Some("thinking" | "redacted_thinking")
        )
    };
    match value {
        Value::Object(object) => {
            object.retain(|_, child| !is_thinking(child));
            object.values_mut().for_each(strip_thinking_blocks);
        }
        Value::Array(items) => {
            items.retain(|child| !is_thinking(child));
            items.iter_mut().for_each(strip_thinking_blocks);
        }
        _ => {}
    }
}

fn normalize_tool_schemas(body: &mut Value) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    for schema in tools
        .iter_mut()
        .filter_map(|tool| tool.get_mut("input_schema"))
    {
        tool_schema::normalize(SchemaPolicy::for_kind(""), schema);
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Event {
    #[serde(rename = "type")]
    kind: Option<String>,
    request_id: Option<String>,
    index: Option<i64>,
    content_block: Option<ContentBlock>,
    message: Option<MessageStart>,
    usage: Option<WireUsage>,
    delta: Option<Delta>,
    error: Option<EventError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Value,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MessageStart {
    usage: Option<WireUsage>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WireUsage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_creation_input_tokens: Option<i64>,
    cache_read_input_tokens: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Delta {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    thinking: Option<String>,
    partial_json: Option<String>,
    signature: Option<String>,
    stop_reason: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EventError {
    #[serde(rename = "type")]
    kind: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug)]
struct ToolBlock {
    call_id: String,
    name: String,
    arguments: String,
}

#[derive(Debug)]
struct Thinking {
    started: Instant,
    /// No readable text arrived, only a signature or redacted data.
    opaque: bool,
}

/// Turns the server-sent events of one response into model events.
///
/// Feed it lines as they arrive, then call [`finish`](Self::finish) when the
/// connection ends.
#[derive(Debug)]
pub struct StreamParser {
    model_call_id: String,
    admission: ToolAdmission,
    event: String,
    data: Vec<String>,
    tags: ThinkTagParser,
    tools: HashMap<i64, ToolBlock>,
    open_blocks: HashSet<i64>,
    /// Calls wait for the stop reason: a refused turn must not run its tools.
    calls: Vec<ModelEvent>,
    thinking: Option<Thinking>,
    signature: String,
    usage: Usage,
    stop_reason: String,
    started: bool,
    stopped: bool,
    emitted: bool,
    progressed: bool,
}

impl StreamParser {
    pub fn new(model_call_id: impl Into<String>, admission: ToolAdmission) -> Self {
        Self {
            progressed: false,
            model_call_id: model_call_id.into(),
            admission,
            event: String::new(),
            data: Vec::new(),
            tags: ThinkTagParser::default(),
            tools: HashMap::new(),
            open_blocks: HashSet::new(),
            calls: Vec::new(),
            thinking: None,
            signature: String::new(),
            usage: Usage::default(),
            stop_reason: String::new(),
            started: false,
            stopped: false,
            emitted: false,
        }
    }

    /// Whether the response is complete and nothing more needs reading.
    pub(super) fn is_done(&self) -> bool {
        self.stopped
    }

    /// Whether tool arguments arrived since the last call; they produce no
    /// event until the call is complete.
    pub(super) fn take_progress(&mut self) -> bool {
        std::mem::take(&mut self.progressed)
    }

    pub fn push_line(&mut self, line: &str) -> Result<Vec<ModelEvent>, StreamError> {
        let line = line.trim();
        let mut events = Vec::new();
        if line.is_empty() {
            self.dispatch(&mut events)?;
            self.event.clear();
        } else if let Some(name) = line.strip_prefix("event:") {
            self.event = name.trim().to_string();
        } else if let Some(data) = line.strip_prefix("data:") {
            self.data.push(data.trim().to_string());
        }
        Ok(events)
    }

    /// Some relays omit only `message_stop`; that is accepted once everything
    /// else shows the turn completed.
    pub fn finish(mut self) -> Result<Vec<ModelEvent>, StreamError> {
        let mut events = Vec::new();
        self.dispatch(&mut events)?;
        if !self.stopped {
            if !(self.started && !self.stop_reason.is_empty() && self.open_blocks.is_empty()) {
                return Err(self.truncated());
            }
            self.turn_finished(&mut events)?;
        }
        // Releases anything that arrived after `message_stop`.
        self.flush_text(&mut events);
        self.complete_thinking(&mut events);
        Ok(events)
    }

    fn truncated(&self) -> StreamError {
        if self.emitted {
            StreamError::Interrupted
        } else {
            StreamError::EndedWithoutOutput
        }
    }

    fn dispatch(&mut self, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        let data = std::mem::take(&mut self.data).join("\n");
        if self.event.is_empty() || data.is_empty() || data.trim() == "[DONE]" {
            return Ok(());
        }
        let event = serde_json::from_str::<Option<Event>>(&data)
            .map_err(|e| StreamError::Decode(e.to_string()))?
            .unwrap_or_default();
        if self.event == "error" || event.kind.as_deref().map(str::trim) == Some("error") {
            return Err(self.provider_error(event));
        }
        let index = event.index.unwrap_or_default();
        match self.event.as_str() {
            "message_start" => {
                self.started = true;
                self.record_usage(event.message.and_then(|m| m.usage));
            }
            "content_block_start" => {
                self.open_blocks.insert(index);
                self.block_start(index, event.content_block.unwrap_or_default(), events)?;
            }
            "content_block_delta" => {
                self.block_delta(index, event.delta.unwrap_or_default(), events);
            }
            "content_block_stop" => self.block_stop(index, events)?,
            "message_delta" => {
                self.record_usage(event.usage);
                let reason = event.delta.and_then(|d| d.stop_reason).unwrap_or_default();
                if !reason.trim().is_empty() {
                    self.stop_reason = reason.trim().to_string();
                }
            }
            "message_stop" => self.turn_finished(events)?,
            _ => {}
        }
        Ok(())
    }

    fn block_start(
        &mut self,
        index: i64,
        block: ContentBlock,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), StreamError> {
        match block.kind.unwrap_or_default().trim() {
            "thinking" | "redacted_thinking" => {
                self.thinking.get_or_insert_with(|| Thinking {
                    started: Instant::now(),
                    opaque: true,
                });
            }
            "tool_use" => {
                self.flush_text(events);
                self.complete_thinking(events);
                let name = self
                    .admission
                    .resolve(&block.name.unwrap_or_default())
                    .ok_or_else(|| {
                        StreamError::ToolAdmission(
                            "provider returned tool not advertised for this request".into(),
                        )
                    })?
                    .to_string();
                let empty = match &block.input {
                    Value::Null => true,
                    Value::Object(object) => object.is_empty(),
                    Value::Array(items) => items.is_empty(),
                    _ => false,
                };
                let arguments = if empty {
                    String::new()
                } else {
                    go_json::encode(&block.input)
                };
                let id = block.id.unwrap_or_default();
                self.tools.insert(
                    index,
                    ToolBlock {
                        call_id: namespace_tool_call_id(&self.model_call_id, &id),
                        name,
                        arguments,
                    },
                );
                self.emitted = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn block_delta(&mut self, index: i64, delta: Delta, events: &mut Vec<ModelEvent>) {
        let kind = delta.kind.unwrap_or_default();
        match kind.as_str() {
            "text_delta" => {
                for part in self.tags.consume(&delta.text.unwrap_or_default()) {
                    self.tagged(part, events);
                }
            }
            "thinking_delta" => {
                self.thinking_delta(delta.thinking.unwrap_or_default(), events);
            }
            _ => {}
        }
        if let Some(signature) = delta.signature.filter(|s| !s.is_empty()) {
            self.signature = signature.trim().to_string();
        }
        if kind == "input_json_delta"
            && let Some(tool) = self.tools.get_mut(&index)
        {
            self.progressed = true;
            tool.arguments
                .push_str(&delta.partial_json.unwrap_or_default());
        }
    }

    fn block_stop(&mut self, index: i64, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        self.open_blocks.remove(&index);
        let Some(tool) = self.tools.remove(&index) else {
            self.flush_text(events);
            self.complete_thinking(events);
            return Ok(());
        };
        let arguments = match tool.arguments.trim() {
            "" => "{}",
            arguments => arguments,
        };
        if !serde_json::from_str::<Value>(arguments).is_ok_and(|v| v.is_object()) {
            return Err(StreamError::Decode(format!(
                "anthropic returned incomplete or malformed tool input for {}",
                tool.name
            )));
        }
        self.calls.push(ModelEvent::ToolCall {
            call_id: tool.call_id,
            provider_call_id: String::new(),
            arguments: arguments.to_string(),
            name: tool.name,
            item_id: String::new(),
            item_status: String::new(),
        });
        self.emitted = true;
        Ok(())
    }

    fn tagged(&mut self, part: TaggedPart, events: &mut Vec<ModelEvent>) {
        match part {
            TaggedPart::Text(text) => {
                self.complete_thinking(events);
                self.emitted = true;
                events.push(ModelEvent::TextDelta(text));
            }
            TaggedPart::Reasoning(text) => self.thinking_delta(text, events),
            TaggedPart::ThinkingCompleted => self.complete_thinking(events),
        }
    }

    fn thinking_delta(&mut self, text: String, events: &mut Vec<ModelEvent>) {
        if text.is_empty() {
            return;
        }
        self.thinking
            .get_or_insert_with(|| Thinking {
                started: Instant::now(),
                opaque: false,
            })
            .opaque = false;
        self.emitted = true;
        events.push(ModelEvent::ThinkingDelta(text));
    }

    fn flush_text(&mut self, events: &mut Vec<ModelEvent>) {
        if let Some(part) = self.tags.flush() {
            self.tagged(part, events);
        }
    }

    fn complete_thinking(&mut self, events: &mut Vec<ModelEvent>) {
        let Some(thinking) = self.thinking.take() else {
            return;
        };
        self.emitted = true;
        events.push(ModelEvent::ThinkingCompleted {
            duration_ms: i32::try_from(thinking.started.elapsed().as_millis()).unwrap_or(i32::MAX),
            signature: std::mem::take(&mut self.signature),
            opaque: thinking.opaque,
            item: None,
        });
    }

    fn record_usage(&mut self, wire: Option<WireUsage>) {
        let Some(wire) = wire else { return };
        let usage = &mut self.usage;
        let mut record = |value: Option<i64>, target: &mut i64| {
            if let Some(value) = value {
                usage.present = true;
                *target = value.max(0);
            }
            value.is_some()
        };
        let (mut input, mut output) = (0, 0);
        let (mut read, mut write) = (0, 0);
        let has_input = record(wire.input_tokens, &mut input);
        let has_output = record(wire.output_tokens, &mut output);
        let has_read = record(wire.cache_read_input_tokens, &mut read);
        let has_write = record(wire.cache_creation_input_tokens, &mut write);
        if has_input {
            usage.input_tokens = input;
        }
        if has_output {
            usage.output_tokens = output;
        }
        if has_read {
            usage.cache_read_present = true;
            usage.cache_read_tokens = read;
        }
        if has_write {
            usage.cache_write_present = true;
            usage.cache_write_tokens = write;
        }
    }

    fn turn_finished(&mut self, events: &mut Vec<ModelEvent>) -> Result<(), StreamError> {
        if self.stopped {
            return Ok(());
        }
        if !self.open_blocks.is_empty() {
            return Err(self.truncated());
        }
        self.flush_text(events);
        self.complete_thinking(events);
        if self.stop_reason.is_empty() {
            self.stop_reason = "message_stop".into();
        }
        let calls = std::mem::take(&mut self.calls);
        if !self.stop_reason.eq_ignore_ascii_case("refusal") {
            events.extend(calls);
        }
        events.push(ModelEvent::TurnFinished {
            finish_reason: self.stop_reason.clone(),
            usage: self.usage.clone(),
        });
        self.stopped = true;
        Ok(())
    }

    fn provider_error(&self, event: Event) -> StreamError {
        let mut message = "anthropic provider error".to_string();
        if let Some(error) = event.error {
            let labelled: Vec<String> = [
                ("type", error.kind),
                ("code", error.code),
                ("request_id", event.request_id),
            ]
            .into_iter()
            .filter_map(|(label, value)| {
                let value = value.unwrap_or_default();
                let value = value.trim();
                (!value.is_empty()).then(|| format!("{label}={value}"))
            })
            .collect();
            let detail = error.message.unwrap_or_default();
            let detail = detail.trim();
            if !labelled.is_empty() {
                message = format!("{message} {}", labelled.join(" "));
            }
            if !detail.is_empty() {
                message = format!("{message}: {detail}");
            }
        }
        if self.emitted {
            StreamError::InterruptedByProvider(format!(
                "anthropic provider stream failed after output: {message}: unexpected EOF"
            ))
        } else {
            StreamError::Provider(message)
        }
    }
}
