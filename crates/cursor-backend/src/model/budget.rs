//! Keeps a request inside the model's context window before it is sent.
//!
//! The estimates are deliberately generous heuristics, not tokenizer counts.

use cursor_core::modelcontext;
use serde_json::{Map, Value, json};

use super::go_json;
use super::types::StreamRequest;

const DEFAULT_OUTPUT_TOKENS: i64 = 4096;
const ANTHROPIC_DEFAULT_OUTPUT_TOKENS: i64 = 65536;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BudgetError {
    /// The caller may compact the conversation and try again.
    #[error(
        "context budget exceeded: estimated input {input} + reserved output {output} \
         exceeds window {window}"
    )]
    Exceeded {
        window: i64,
        input: i64,
        output: i64,
    },
    #[error("invalid context budget: {0}")]
    Invalid(String),
}

fn text_tokens(text: &str) -> i64 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    let newlines = text.matches('\n').count();
    i64::try_from(text.len().div_ceil(3) + newlines).unwrap_or(i64::MAX)
}

/// The smallest of the model's own window and the configured limits.
fn context_window(request: &StreamRequest, model_id: &str) -> i64 {
    modelcontext::resolve_context_budget(json!({
        "ModelID": model_id,
        "ConfiguredTokens": request.resolved_context_window_tokens,
        "RequestedTokens": request.requested_context_window_tokens,
        "CeilingTokens": request.context_window_tokens,
    }))
    .ok()
    .and_then(|budget| budget["EffectiveTokens"].as_i64())
    .unwrap_or(200_000)
}

/// Lowers a generated output limit to what the model and window leave room for.
fn fit_output(
    request: &StreamRequest,
    model_id: &str,
    window: i64,
    input: i64,
    output: i64,
) -> i64 {
    if request.output_safety_tokens <= 0 {
        return output;
    }
    let mut fitted = output;
    let limit = modelcontext::max_output_tokens(model_id.to_string()).unwrap_or(0);
    if limit > 0 {
        fitted = fitted.min(limit);
    }
    let remaining = window - input - request.output_safety_tokens;
    // A small window may still use a shorter answer than the default.
    if remaining > 0 && remaining < fitted {
        fitted = remaining;
    }
    fitted
}

fn check(window: i64, input: i64, output: i64) -> Result<(), BudgetError> {
    if input > window || output > window - input {
        return Err(BudgetError::Exceeded {
            window,
            input,
            output,
        });
    }
    Ok(())
}

/// Checks the logical request before it is converted to a protocol, lowering
/// its output limit if that makes it fit.
pub fn fit_request(request: &mut StreamRequest) -> Result<(), BudgetError> {
    let mut input = 256;
    for message in &request.messages {
        input += 8;
        for text in [
            &message.role,
            &message.content,
            &message.reasoning_content,
            &message.reasoning_signature,
            &message.tool_call_id,
            &message.name,
        ] {
            input += text_tokens(text);
        }
        for part in &message.content_parts {
            if part.part_type == "image" {
                input += 1024;
            } else if message.content.trim().is_empty() {
                input += text_tokens(&part.text);
            }
        }
        for call in &message.tool_calls {
            input += 6;
            for text in [
                &call.id,
                &call.call_type,
                &call.function.name,
                &call.function.arguments,
            ] {
                input += text_tokens(text);
            }
        }
    }
    for tool in &request.tools {
        // 工具描述的源文件带缩进，协议层会紧凑序列化。只改变预估，不改写工具或放宽最终检查。
        input += match serde_json::from_str::<Value>(tool) {
            Ok(value) => text_tokens(&go_json::encode(&value)),
            Err(_) => text_tokens(tool),
        };
    }
    let anthropic = request.provider == "anthropic";
    let mut output = request.max_tokens;
    if anthropic {
        output = [request.anthropic_max_tokens, request.max_tokens]
            .into_iter()
            .find(|&tokens| tokens > 0)
            .unwrap_or(ANTHROPIC_DEFAULT_OUTPUT_TOKENS);
    }
    if output <= 0 {
        output = DEFAULT_OUTPUT_TOKENS;
    }
    let model = request.provider_model_id.clone();
    let window = context_window(request, &model);
    let fitted = fit_output(request, &model, window, input, output);
    if fitted < output {
        output = fitted;
        request.max_tokens = fitted;
        if anthropic {
            request.anthropic_max_tokens = fitted;
        }
    }
    check(window, input, output)
}

/// Which body fields carry the output limit.
#[derive(Clone, Copy)]
pub(super) enum OutputField {
    Anthropic,
    Chat(&'static str),
    Responses,
    Gemini,
}

/// Checks the finished body, adding the output limit if it has none.
pub(super) fn apply(
    request: &StreamRequest,
    body: &mut Map<String, Value>,
    field: OutputField,
) -> Result<(), BudgetError> {
    let (name, fields): (&str, &[&str]) = match field {
        OutputField::Anthropic => ("max_tokens", &["max_tokens"]),
        OutputField::Chat(name) => (name, &["max_tokens", "max_completion_tokens"]),
        OutputField::Responses => ("max_output_tokens", &["max_output_tokens"]),
        OutputField::Gemini => ("maxOutputTokens", &["maxOutputTokens"]),
    };
    let gemini = matches!(field, OutputField::Gemini);
    let mut output = 0;
    for field in fields {
        let value = match gemini {
            true => body.get("generationConfig").and_then(|c| c.get(*field)),
            false => body.get(*field),
        };
        if let Some(value) = value.filter(|value| !value.is_null()) {
            output = output.max(positive(value).ok_or_else(|| {
                BudgetError::Invalid(format!("{field} must be a positive platform-sized integer"))
            })?);
        }
    }
    if output == 0 {
        output = request.max_tokens;
        if matches!(field, OutputField::Anthropic) && request.anthropic_max_tokens > 0 {
            output = request.anthropic_max_tokens;
        }
        if output <= 0 {
            output = DEFAULT_OUTPUT_TOKENS;
        }
        container(body, gemini)?.insert(name.into(), output.into());
    }

    let mut redacted = Value::Object(body.clone());
    let images = redact_images(&mut redacted);
    let input = text_tokens(&go_json::encode(&redacted)) + images * 1024 + 256;

    let mut model = request.upstream_model().to_string();
    let mut request = request.clone();
    // The configured window stays a ceiling even if the body names a model.
    request.context_window_tokens = context_window(&request, &model);
    if !gemini
        && let Some(wire) = body.get("model").and_then(Value::as_str)
        && !wire.trim().is_empty()
    {
        model = wire.to_string();
    }
    let window = context_window(&request, &model);
    let fitted = fit_output(&request, &model, window, input, output);
    if fitted < output {
        let container = container(body, gemini)?;
        for field in fields {
            if container.get(*field).and_then(positive).unwrap_or(0) > fitted {
                container.insert((*field).into(), fitted.into());
            }
        }
        output = fitted;
    }
    check(window, input, output)
}

fn container(
    body: &mut Map<String, Value>,
    gemini: bool,
) -> Result<&mut Map<String, Value>, BudgetError> {
    if !gemini {
        return Ok(body);
    }
    let config = body.entry("generationConfig").or_insert(Value::Null);
    if config.is_null() {
        *config = json!({});
    }
    config
        .as_object_mut()
        .ok_or_else(|| BudgetError::Invalid("generationConfig must be an object".into()))
}

fn positive(value: &Value) -> Option<i64> {
    let number = value.as_i64().or_else(|| {
        let number = value.as_f64()?;
        // The cast is exact below 2^63.
        (number.fract() == 0.0 && number < 9.223_372_036_854_775e18).then_some(number as i64)
    })?;
    (number > 0).then_some(number)
}

/// Replaces image bytes, which would swamp the text estimate, and counts the
/// images. Everything else stays in.
fn redact_images(value: &mut Value) -> i64 {
    match value {
        Value::Array(items) => items.iter_mut().map(redact_images).sum(),
        Value::Object(object) => {
            let kind = object
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_image = matches!(kind, "image" | "image_url" | "input_image");
            let mut images = i64::from(is_image);
            if ["fileData", "file_data"]
                .iter()
                .any(|key| object.get(*key).is_some_and(|v| !v.is_null()))
            {
                images += 1;
            }
            for (key, child) in object.iter_mut() {
                match key.as_str() {
                    "source" if is_image => {
                        if child["type"] == "base64" && child.get("data").is_some() {
                            child["data"] = "[image data]".into();
                        }
                    }
                    "inlineData" | "inline_data" => {
                        let mime = ["mimeType", "mime_type"]
                            .iter()
                            .filter_map(|k| child.get(*k).and_then(Value::as_str))
                            .find(|mime| !mime.is_empty())
                            .unwrap_or_default();
                        let image = mime.to_lowercase().starts_with("image/");
                        if image && child.get("data").is_some() {
                            child["data"] = "[image data]".into();
                            images += 1;
                        }
                    }
                    "image_url" | "url" if is_image => {
                        let url = match &mut *child {
                            Value::Object(image) => image.get_mut("url"),
                            other => Some(other),
                        };
                        if let Some(url) = url
                            && url.as_str().is_some_and(|u| u.starts_with("data:image/"))
                        {
                            *url = "[image data URL]".into();
                        }
                    }
                    _ => {}
                }
                images += redact_images(child);
            }
            images
        }
        _ => 0,
    }
}
