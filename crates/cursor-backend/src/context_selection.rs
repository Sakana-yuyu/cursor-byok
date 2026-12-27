//! How a requested model's context-window and effort selections are read
//! (Go `backend/forwarder/context_selection.go` and the extraction half of
//! `service_intent.go`).
//!
//! The variant string carries menu attributes on its right end —
//! `:context=200k`-style key-values first, then a legacy `:effort` suffix
//! — while colons inside the model id itself are preserved. Parameter and
//! exploded-menu selections merge without silent overrides.

use cursor_proto::agent::v1::{AgentClientMessage, RequestedModel};

use cursor_core::modelcontext::normalize_standard_thinking_effort;

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// A positive decimal token count that fits a protocol int32 (Go
/// `parseContextWindowTokens`).
pub fn parse_context_window_tokens(raw: &str) -> Result<i32, String> {
    if raw.is_empty() {
        return Err("context must be a positive decimal token count".to_owned());
    }
    if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid context token count {raw:?}"));
    }
    match raw.parse::<i64>() {
        Ok(value) if value > 0 && value <= i32::MAX as i64 => Ok(value as i32),
        _ => Err(format!(
            "context token count {raw:?} must be between 1 and 2147483647"
        )),
    }
}

/// The selections of parameters and the exploded menu merged: two
/// different answers are an error, the same answer twice is fine (Go
/// `parseRequestedContextWindowTokens`).
pub fn parse_requested_context_window_tokens(
    model: Option<&RequestedModel>,
) -> Result<i32, String> {
    let Some(model) = model else {
        return Ok(0);
    };
    let mut selected = 0i32;
    fn merge(selected: &mut i32, value: i32) -> Result<(), String> {
        if *selected != 0 && *selected != value {
            return Err(format!(
                "conflicting context token counts: {} and {}",
                *selected, value
            ));
        }
        *selected = value;
        Ok(())
    }
    for parameter in &model.parameters {
        if parameter.id != "context" {
            continue;
        }
        let value = parse_context_window_tokens(&parameter.value)?;
        merge(&mut selected, value)?;
    }
    if model.is_variant_string_representation {
        let (_, _, value) = parse_runtime_model_variant_string(&model.model_id)?;
        if value != 0 {
            merge(&mut selected, value)?;
        }
    }
    Ok(selected)
}

/// The variant string with its menu attributes removed from the right
/// (Go `parseRuntimeModelVariantString`): `:context=` and `:fast` suffixes
/// first, then the legacy effort suffix.
pub fn parse_runtime_model_variant_string(raw: &str) -> Result<(String, String, i32), String> {
    let mut text = raw.trim().to_owned();
    let mut context_tokens = 0i32;
    while let Some(index) = text.rfind(':') {
        if index == 0 {
            break;
        }
        let suffix = &text[index + 1..];
        let Some((key, value)) = suffix.split_once('=') else {
            break;
        };
        if key != "context" && key != "fast" {
            break;
        }
        if key == "context" {
            let parsed = parse_context_window_tokens(value)?;
            if context_tokens != 0 && context_tokens != parsed {
                return Err(format!(
                    "conflicting variant context token counts: {context_tokens} and {parsed}"
                ));
            }
            context_tokens = parsed;
        }
        text = text[..index].trim().to_owned();
    }
    let (mut model_id, effort) = split_legacy_runtime_thinking_effort_variant_string(&text);
    if model_id.is_empty() {
        model_id = text;
    }
    Ok((model_id, effort, context_tokens))
}

/// The legacy split: the whole text is an effort, or `model:effort` with
/// the effort standard or a trusted custom token (Go
/// `splitLegacyRuntimeThinkingEffortVariantString`).
pub fn split_legacy_runtime_thinking_effort_variant_string(raw: &str) -> (String, String) {
    let text = raw.trim();
    if text.is_empty() {
        return (String::new(), String::new());
    }
    let effort = normalize_standard_thinking_effort(text);
    if !effort.is_empty() {
        return (String::new(), effort.to_owned());
    }
    let Some(index) = text.rfind(':') else {
        return (String::new(), String::new());
    };
    if index == 0 || index == text.len() - 1 {
        return (String::new(), String::new());
    }
    let model_id = text[..index].trim();
    let suffix = &text[index + 1..];
    let mut effort = normalize_standard_thinking_effort(suffix).to_owned();
    if effort.is_empty() {
        // A custom channel effort suffix splits too, so it can round-trip
        // on a variant (exploded) client.
        effort = custom_runtime_thinking_effort_token(suffix);
    }
    if model_id.is_empty() || effort.is_empty() {
        return (String::new(), String::new());
    }
    (model_id.to_owned(), effort)
}

/// The model id and effort of a variant string (Go
/// `splitRuntimeThinkingEffortVariantString`). An effort-only string keeps
/// its legacy meaning; a bare model id is no split at all.
pub fn split_runtime_thinking_effort_variant_string(raw: &str) -> (String, String) {
    let Ok((model_id, effort, _)) = parse_runtime_model_variant_string(raw) else {
        return (String::new(), String::new());
    };
    if !normalize_standard_thinking_effort(raw.trim()).is_empty() {
        return (String::new(), effort);
    }
    if effort.is_empty() && model_id == raw.trim() {
        return (String::new(), String::new());
    }
    (model_id, effort)
}

/// A custom effort token worth trusting: the channel shape constraint,
/// at least two characters, at least one letter — so a `gpt:5`-style id
/// substring is never mistaken for an effort (Go
/// `customRuntimeThinkingEffortToken`).
pub fn custom_runtime_thinking_effort_token(raw: &str) -> String {
    let token = cursor_core::modelcontext::normalize_custom_thinking_effort(raw.to_owned())
        .unwrap_or_default();
    if token.len() < 2 {
        return String::new();
    }
    if token.bytes().any(|byte| byte.is_ascii_lowercase()) {
        return token;
    }
    String::new()
}

/// The parameter ids that mean thinking effort (Go
/// `isRuntimeThinkingEffortParameterID`).
pub fn is_runtime_thinking_effort_parameter_id(raw: &str) -> bool {
    matches!(
        raw.trim().to_lowercase().as_str(),
        "thinking_effort"
            | "effort"
            | "reasoning"
            | "reasoning_effort"
            | "thinking_intensity"
            | "anthropic_thinking_effort"
            | "openai_reasoning_effort"
    )
}

/// The effort a requested model asks for: the parameter first (standard
/// or trusted custom), then the variant string (Go
/// `extractRuntimeThinkingEffortFromRequestedModel`).
pub fn extract_runtime_thinking_effort_from_requested_model(
    model: Option<&RequestedModel>,
) -> String {
    let Some(model) = model else {
        return String::new();
    };
    for parameter in &model.parameters {
        if !is_runtime_thinking_effort_parameter_id(&parameter.id) {
            continue;
        }
        let effort = normalize_standard_thinking_effort(&parameter.value);
        if !effort.is_empty() {
            return effort.to_owned();
        }
        let custom = custom_runtime_thinking_effort_token(&parameter.value);
        if !custom.is_empty() {
            return custom;
        }
    }
    if model.is_variant_string_representation {
        let (_, effort) = split_runtime_thinking_effort_variant_string(&model.model_id);
        if !effort.is_empty() {
            return effort;
        }
        return normalize_standard_thinking_effort(&model.model_id).to_owned();
    }
    String::new()
}

/// Go `extractRuntimeThinkingEffort`.
pub fn extract_runtime_thinking_effort(message: &AgentClientMessage) -> String {
    use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
    match message.message.as_ref() {
        Some(ClientMessage::RunRequest(run_request)) => {
            extract_runtime_thinking_effort_from_requested_model(
                run_request.requested_model.as_ref(),
            )
        }
        Some(ClientMessage::PrewarmRequest(prewarm)) => {
            extract_runtime_thinking_effort_from_requested_model(prewarm.requested_model.as_ref())
        }
        _ => String::new(),
    }
}

/// Go `extractRequestedMaxMode`.
pub fn extract_requested_max_mode(message: &AgentClientMessage) -> bool {
    use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
    match message.message.as_ref() {
        Some(ClientMessage::RunRequest(run_request)) => run_request
            .requested_model
            .as_ref()
            .is_some_and(|model| model.max_mode),
        Some(ClientMessage::PrewarmRequest(prewarm)) => prewarm
            .requested_model
            .as_ref()
            .is_some_and(|model| model.max_mode),
        _ => false,
    }
}

/// The model id of a requested model: the variant split when the string
/// is exploded, the raw id when the split fails so the user's choice is
/// never lost (Go `extractRequestedModelIDFromRequestedModel`).
pub fn extract_requested_model_id_from_requested_model(model: Option<&RequestedModel>) -> String {
    let Some(model) = model else {
        return String::new();
    };
    if model.is_variant_string_representation {
        let (model_id, _) = split_runtime_thinking_effort_variant_string(&model.model_id);
        if !model_id.is_empty() {
            return model_id;
        }
        return model.model_id.trim().to_owned();
    }
    model.model_id.trim().to_owned()
}

/// Go `extractRequestedModelID`.
pub fn extract_requested_model_id(message: &AgentClientMessage) -> String {
    use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
    match message.message.as_ref() {
        Some(ClientMessage::RunRequest(run_request)) => first_non_empty(&[
            &extract_requested_model_id_from_requested_model(run_request.requested_model.as_ref()),
            &run_request
                .model_details
                .as_ref()
                .map(|details| details.model_id.trim().to_owned())
                .unwrap_or_default(),
        ]),
        Some(ClientMessage::PrewarmRequest(prewarm)) => first_non_empty(&[
            &extract_requested_model_id_from_requested_model(prewarm.requested_model.as_ref()),
            &prewarm
                .model_details
                .as_ref()
                .map(|details| details.model_id.trim().to_owned())
                .unwrap_or_default(),
        ]),
        _ => String::new(),
    }
}

/// The display name the client sent for the model, or nothing (the
/// channel-resolution half of Go `resolveRequestedModelName` stays with
/// the service).
pub fn extract_requested_model_name(message: &AgentClientMessage) -> String {
    use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
    let details = match message.message.as_ref() {
        Some(ClientMessage::RunRequest(run_request)) => run_request.model_details.as_ref(),
        Some(ClientMessage::PrewarmRequest(prewarm)) => prewarm.model_details.as_ref(),
        _ => None,
    };
    let Some(details) = details else {
        return String::new();
    };
    first_non_empty(&[
        &details.display_name,
        &details.display_name_short,
        &details.display_model_id,
        &details.model_id,
    ])
}
