//! Reads the model choice out of what the client asked for (Go
//! `backend/forwarder/context_selection.go` and `service_intent.go`).

use cursor_core::modelcontext::normalize_custom_thinking_effort;
use cursor_proto::agent::v1::RequestedModel;

use crate::go_fmt::quoted;

/// The id of the model asked for. A variant string carries menu choices after
/// the id, separated by colons.
pub fn model_id(model: &RequestedModel) -> String {
    let id = model.model_id.trim();
    if model.is_variant_string_representation
        && let Ok(variant) = parse_variant(id)
    {
        return variant.model_id.to_owned();
    }
    id.to_owned()
}

/// How hard the model should think, or "" when the client did not say.
pub fn thinking_effort(model: &RequestedModel) -> String {
    for parameter in &model.parameters {
        let named_effort = matches!(
            parameter.id.trim().to_lowercase().as_str(),
            "thinking_effort"
                | "effort"
                | "reasoning"
                | "reasoning_effort"
                | "thinking_intensity"
                | "anthropic_thinking_effort"
                | "openai_reasoning_effort"
        );
        if !named_effort {
            continue;
        }
        // A channel may offer levels of its own beside the standard ones.
        let effort = standard_effort(&parameter.value)
            .map(str::to_owned)
            .or_else(|| custom_effort(&parameter.value));
        if let Some(effort) = effort {
            return effort;
        }
    }
    if model.is_variant_string_representation
        && let Ok(variant) = parse_variant(&model.model_id)
    {
        return variant.effort;
    }
    String::new()
}

/// The context size the client picked, from a parameter or a variant string;
/// 0 when it picked none. Two different picks are an error.
pub(super) fn context_window_tokens(model: Option<&RequestedModel>) -> Result<i32, String> {
    let Some(model) = model else {
        return Ok(0);
    };
    let mut selected = 0;
    let mut merge = |value: i32| {
        if selected != 0 && selected != value {
            return Err(format!(
                "conflicting context token counts: {selected} and {value}"
            ));
        }
        selected = value;
        Ok(())
    };
    for parameter in &model.parameters {
        if parameter.id == "context" {
            merge(token_count(&parameter.value)?)?;
        }
    }
    if model.is_variant_string_representation {
        let value = parse_variant(&model.model_id)?.context_tokens;
        if value != 0 {
            merge(value)?;
        }
    }
    Ok(selected)
}

fn token_count(raw: &str) -> Result<i32, String> {
    if raw.is_empty() {
        return Err("context must be a positive decimal token count".into());
    }
    if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid context token count {}", quoted(raw)));
    }
    match raw.parse() {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(format!(
            "context token count {} must be between 1 and 2147483647",
            quoted(raw)
        )),
    }
}

struct Variant<'a> {
    model_id: &'a str,
    effort: String,
    context_tokens: i32,
}

/// Takes menu attributes off the right, keeping colons that belong to the id.
fn parse_variant(raw: &str) -> Result<Variant<'_>, String> {
    let mut text = raw.trim();
    let mut context_tokens = 0;
    while let Some(index) = text.rfind(':').filter(|&index| index > 0) {
        let Some((key @ ("context" | "fast"), value)) = text[index + 1..].split_once('=') else {
            break;
        };
        if key == "context" {
            let parsed = token_count(value)?;
            if context_tokens != 0 && context_tokens != parsed {
                return Err(format!(
                    "conflicting variant context token counts: {context_tokens} and {parsed}"
                ));
            }
            context_tokens = parsed;
        }
        text = text[..index].trim();
    }
    let (base, effort) = split_legacy_variant(text);
    Ok(Variant {
        model_id: if base.is_empty() { text } else { base },
        effort,
        context_tokens,
    })
}

/// `id:effort`, or an effort alone. Both halves are "" when it is neither.
fn split_legacy_variant(text: &str) -> (&str, String) {
    if let Some(effort) = standard_effort(text) {
        return ("", effort.to_owned());
    }
    let Some((base, suffix)) = text.rsplit_once(':') else {
        return ("", String::new());
    };
    let base = base.trim();
    let effort = standard_effort(suffix)
        .map(str::to_owned)
        .or_else(|| custom_effort(suffix));
    match effort {
        Some(effort) if !base.is_empty() => (base, effort),
        _ => ("", String::new()),
    }
}

fn standard_effort(raw: &str) -> Option<&'static str> {
    Some(match raw.trim().to_lowercase().as_str() {
        "disabled" | "disable" | "off" | "none" | "false" | "no" | "0" => "disabled",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "very_high" | "very-high" | "veryhigh" | "x-high" | "extra_high"
        | "extra-high" | "extrahigh" => "xhigh",
        "max" | "maximum" => "max",
        _ => return None,
    })
}

/// A channel's own level. It needs two characters and a letter, so that a piece
/// of an id such as the `5` of `gpt:5` is not taken for one.
fn custom_effort(raw: &str) -> Option<String> {
    let token = normalize_custom_thinking_effort(raw.to_owned()).ok()?;
    (token.len() >= 2 && token.bytes().any(|byte| byte.is_ascii_lowercase())).then_some(token)
}
