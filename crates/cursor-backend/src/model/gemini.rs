//! Google's native `generateContent` protocol.
//!
//! Request building and response parsing only; the caller does the I/O.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_core::modelchannel;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::admission::{ToolAdmission, admit_gemini};
use super::budget::{self, OutputField};
use super::compatibility;
use super::go_json;
use super::image;
use super::tool_params::{function_name, normalize_descriptor};
use super::tool_schema::{self, SchemaPolicy};
use super::types::PrepareError;
use super::types::{Message, ModelEvent, StreamError, StreamRequest, Usage};

/// The URL a streaming request is sent to.
pub fn endpoint_url(base_url: &str, model_id: &str) -> String {
    modelchannel::resolve_transport_plan(json!({
        "Provider": "gemini",
        "BaseURL": base_url,
        "ModelID": model_id,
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
pub fn prepare(
    request: &StreamRequest,
    explicit_kind: &str,
) -> Result<PreparedRequest, PrepareError> {
    let mut body = request_body(request)?;
    let policy =
        compatibility::classify(&request.base_url, request.upstream_model(), explicit_kind);
    if policy.strip_private_fields {
        compatibility::strip_private_fields(&mut body);
    }
    if let Some(groups) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for schema in groups
            .iter_mut()
            .filter_map(|group| group.get_mut("functionDeclarations"))
            .filter_map(Value::as_array_mut)
            .flatten()
            .filter_map(|declaration| declaration.get_mut("parametersJsonSchema"))
        {
            tool_schema::normalize(SchemaPolicy::gemini(), schema);
        }
    }
    let admission = admit_gemini(&mut body).map_err(|e| e.to_string())?;
    if let Some(body) = body.as_object_mut() {
        budget::apply(request, body, OutputField::Gemini)?;
    }
    Ok(PreparedRequest {
        body: go_json::encode(&body),
        admission,
    })
}

fn request_body(request: &StreamRequest) -> Result<Value, String> {
    let provider_ids: HashMap<&str, &str> = request
        .messages
        .iter()
        .flat_map(|message| &message.tool_calls)
        .map(|call| (call.id.trim(), call.openai_responses_call_id.trim()))
        .filter(|(id, provider)| !id.is_empty() && !provider.is_empty())
        .collect();

    let mut system = Vec::new();
    let mut contents = Vec::new();
    for message in &request.messages {
        let role = message.role.trim();
        if role == "system" {
            let text = message.text();
            if !text.trim().is_empty() {
                system.push(json!({ "text": text.trim() }));
            }
            continue;
        }
        let parts = message_parts(message, &provider_ids)?;
        if !parts.is_empty() {
            let role = if role == "assistant" { "model" } else { "user" };
            contents.push(json!({ "role": role, "parts": parts }));
        }
    }

    let mut body = json!({ "contents": contents });
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": system });
    }
    let mut generation = Map::new();
    if request.max_tokens > 0 {
        generation.insert("maxOutputTokens".into(), request.max_tokens.into());
    }
    let effort = request.reasoning_effort.trim();
    if !effort.is_empty() {
        let budget = thinking_budget(effort);
        let mut thinking = json!({ "thinkingBudget": budget });
        if budget > 0 {
            thinking["includeThoughts"] = true.into();
        }
        generation.insert("thinkingConfig".into(), thinking);
    }
    if !generation.is_empty() {
        body["generationConfig"] = generation.into();
    }
    let declarations = function_declarations(&request.tools)?;
    if !declarations.is_empty() {
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    Ok(body)
}

fn message_parts(
    message: &Message,
    provider_ids: &HashMap<&str, &str>,
) -> Result<Vec<Value>, String> {
    if message.role.trim() == "tool" {
        let name = match message.name.trim() {
            "" => "tool",
            name => name,
        };
        let mut response = json!({ "name": name, "response": { "content": message.text() } });
        if let Some(id) = provider_ids.get(message.tool_call_id.trim()) {
            response["id"] = (*id).into();
        }
        return Ok(vec![json!({ "functionResponse": response })]);
    }

    let mut parts = Vec::new();
    if message.content_parts.is_empty() && !message.content.trim().is_empty() {
        parts.push(json!({ "text": message.content }));
    }
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" if part.text.is_empty() => {}
            "text" => parts.push(json!({ "text": part.text })),
            "image" => {
                let (data, media_type) = image::resolve(part.image.as_ref())?;
                parts.push(json!({
                    "inlineData": { "mimeType": media_type, "data": STANDARD.encode(data) }
                }));
            }
            _ => {
                return Err(format!(
                    "unsupported gemini content part type: {}",
                    part.part_type.trim()
                ));
            }
        }
    }
    for call in &message.tool_calls {
        let name = call.function.name.trim();
        let mut arguments = json!({});
        if !call.function.arguments.trim().is_empty() {
            arguments = serde_json::from_str(&call.function.arguments)
                .ok()
                .filter(|value: &Value| value.is_object() || value.is_null())
                .ok_or_else(|| format!("decode gemini tool call arguments for {name:?}"))?;
        }
        let mut function_call = json!({ "name": name, "args": arguments });
        let id = call.openai_responses_call_id.trim();
        if !id.is_empty() {
            function_call["id"] = id.into();
        }
        parts.push(json!({ "functionCall": function_call }));
    }
    Ok(parts)
}

fn function_declarations(tools: &[String]) -> Result<Vec<Value>, String> {
    let mut seen = HashSet::new();
    let mut declarations = Vec::new();
    for raw in tools {
        let tool: Option<Map<String, Value>> =
            serde_json::from_str(raw).map_err(|e| format!("decode gemini tool: {e}"))?;
        let Some(mut tool) = tool else { continue };
        if !normalize_descriptor(&mut tool) {
            continue;
        }
        let source = tool
            .get("function")
            .and_then(Value::as_object)
            .unwrap_or(&tool);
        let name = function_name(source);
        if name.is_empty() || !seen.insert(name.to_string()) {
            continue;
        }
        let mut declaration = json!({ "name": name });
        let description = source
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if !description.is_empty() {
            declaration["description"] = description.into();
        }
        if let Some(parameters) = source.get("parameters") {
            declaration["parametersJsonSchema"] = parameters.clone();
        }
        declarations.push(declaration);
    }
    Ok(declarations)
}

fn thinking_budget(effort: &str) -> i64 {
    match effort.to_lowercase().as_str() {
        "disabled" | "disable" | "off" | "none" | "false" | "0" => 0,
        "low" => 2048,
        "high" => 16384,
        "xhigh" | "max" => 24576,
        _ => 8192,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    candidates: Option<Vec<Candidate>>,
    usage_metadata: Option<UsageMetadata>,
    error: Option<ChunkError>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    content: Option<Content>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Content {
    parts: Option<Vec<Part>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    text: Option<String>,
    thought: Option<bool>,
    function_call: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageMetadata {
    prompt_token_count: Option<i64>,
    candidates_token_count: Option<i64>,
    cached_content_token_count: Option<i64>,
    thoughts_token_count: Option<i64>,
    tool_use_prompt_token_count: Option<i64>,
    total_token_count: Option<i64>,
}

#[derive(Deserialize)]
struct ChunkError {
    message: Option<String>,
}

/// Turns the server-sent events of one response into model events.
///
/// Feed it lines as they arrive, then call [`finish`](Self::finish) when the
/// connection ends.
#[derive(Debug)]
pub struct StreamParser {
    model_call_id: String,
    admission: ToolAdmission,
    prompt_tokens: i64,
    candidate_tokens: i64,
    tool_prompt_tokens: i64,
    usage: Usage,
    finish_reason: String,
    emitted_calls: HashSet<String>,
    emitted_text: bool,
    emitted_thinking: bool,
}

impl StreamParser {
    pub fn new(model_call_id: impl Into<String>, admission: ToolAdmission) -> Self {
        Self {
            model_call_id: model_call_id.into(),
            admission,
            prompt_tokens: 0,
            candidate_tokens: 0,
            tool_prompt_tokens: 0,
            usage: Usage::default(),
            finish_reason: String::new(),
            emitted_calls: HashSet::new(),
            emitted_text: false,
            emitted_thinking: false,
        }
    }

    pub fn push_line(&mut self, line: &str) -> Result<Vec<ModelEvent>, StreamError> {
        let mut events = Vec::new();
        let Some(payload) = line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(events);
        };
        if payload.is_empty() || payload == "[DONE]" {
            return Ok(events);
        }
        let chunk: Chunk =
            serde_json::from_str(payload).map_err(|e| StreamError::Decode(e.to_string()))?;
        if let Some(error) = chunk.error {
            return Err(StreamError::Provider(format!(
                "gemini provider error: {}",
                error.message.unwrap_or_default().trim()
            )));
        }
        if let Some(metadata) = chunk.usage_metadata {
            self.record_usage(&metadata);
        }
        let Some(candidate) = chunk.candidates.and_then(|c| c.into_iter().next()) else {
            return Ok(events);
        };
        if let Some(reason) = candidate.finish_reason.filter(|r| !r.is_empty()) {
            self.finish_reason = finish_reason(&reason);
        }

        let mut text = String::new();
        let mut thinking = String::new();
        let parts = candidate.content.and_then(|c| c.parts).unwrap_or_default();
        for (ordinal, part) in parts.into_iter().enumerate() {
            match part.text {
                Some(more) if part.thought == Some(true) => thinking.push_str(&more),
                Some(more) => text.push_str(&more),
                None => {}
            }
            if let Some(call) = part.function_call.filter(|call| !call.is_empty()) {
                events.extend(self.tool_call(&call, ordinal)?);
            }
        }
        if !thinking.is_empty() {
            self.emitted_thinking = true;
            events.push(ModelEvent::ThinkingDelta(thinking));
        }
        if !text.is_empty() {
            self.emitted_text = true;
            events.push(ModelEvent::TextDelta(text));
        }
        Ok(events)
    }

    fn tool_call(
        &mut self,
        call: &Map<String, Value>,
        ordinal: usize,
    ) -> Result<Option<ModelEvent>, StreamError> {
        let not_offered = || {
            StreamError::ToolAdmission(
                "provider returned tool not advertised for this request".into(),
            )
        };
        let name = call
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(not_offered)?
            .trim();
        if name.is_empty() {
            return Ok(None);
        }
        let dispatch_name = self
            .admission
            .resolve(name)
            .ok_or_else(not_offered)?
            .to_string();
        let arguments = go_json::encode(call.get("args").unwrap_or(&Value::Null));
        let provider_call_id = match call.get("id") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(id)) => id.trim().to_string(),
            Some(other) => go_json::encode(other),
        };
        // Stable across repeated snapshots of the same call.
        let seed = format!(
            "{}:{provider_call_id}:{ordinal}:{name}:{}",
            self.model_call_id.trim(),
            arguments.trim()
        );
        let mut call_id = hex::encode(Sha256::digest(seed));
        call_id.truncate(16);
        call_id.insert_str(0, "gemini_synth_");
        Ok(self
            .emitted_calls
            .insert(call_id.clone())
            .then_some(ModelEvent::ToolCall {
                call_id,
                provider_call_id,
                name: dispatch_name,
                arguments,
                item_id: String::new(),
                item_status: String::new(),
            }))
    }

    fn record_usage(&mut self, metadata: &UsageMetadata) {
        let usage = &mut self.usage;
        usage.present = true;
        if let Some(tokens) = metadata.prompt_token_count {
            self.prompt_tokens = tokens.max(0);
        }
        if let Some(tokens) = metadata.cached_content_token_count {
            usage.cache_read_present = true;
            usage.cache_read_tokens = tokens.clamp(0, self.prompt_tokens);
        }
        if let Some(tokens) = metadata.tool_use_prompt_token_count {
            self.tool_prompt_tokens = tokens.max(0);
        }
        if let Some(tokens) = metadata.candidates_token_count {
            self.candidate_tokens = tokens.max(0);
        }
        if let Some(tokens) = metadata.thoughts_token_count {
            usage.reasoning_tokens = tokens.max(0);
        }
        usage.input_tokens = (self.prompt_tokens - usage.cache_read_tokens)
            .max(0)
            .saturating_add(self.tool_prompt_tokens);
        usage.output_tokens = self.candidate_tokens.saturating_add(usage.reasoning_tokens);
        if let Some(total) = metadata.total_token_count {
            // Tokens in the total that no other field explains count as output.
            let accounted = usage
                .input_tokens
                .saturating_add(usage.cache_read_tokens)
                .saturating_add(usage.output_tokens);
            usage.output_tokens += total.max(0).saturating_sub(accounted).max(0);
        }
    }

    /// A complete response always carries a finish reason.
    pub fn finish(self) -> Result<Vec<ModelEvent>, StreamError> {
        if self.finish_reason.is_empty() {
            let silent =
                !self.emitted_text && !self.emitted_thinking && self.emitted_calls.is_empty();
            return Err(if silent {
                StreamError::EndedWithoutOutput
            } else {
                StreamError::Interrupted
            });
        }
        let mut events = Vec::new();
        if self.emitted_thinking {
            events.push(ModelEvent::ThinkingCompleted {
                duration_ms: 0,
                signature: String::new(),
                opaque: false,
                item: None,
            });
        }
        events.push(ModelEvent::TurnFinished {
            finish_reason: self.finish_reason,
            usage: self.usage,
        });
        Ok(events)
    }
}

fn finish_reason(reason: &str) -> String {
    match reason.trim().to_uppercase().as_str() {
        "MAX_TOKENS" => "max_tokens".into(),
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "MALFORMED_FUNCTION_CALL" => "refusal".into(),
        "STOP" | "" => "stop".into(),
        _ => reason.trim().to_lowercase(),
    }
}
