//! How many tokens a provider request may ask for in its answer, and whether
//! the request fits the model's window at all (Go `service_provider.go`).

use cursor_core::modelcontext;

use crate::recovery::OUTPUT_SAFETY_TOKENS;
use crate::shell_circuit::lower;

/// What a request asks for when nothing says otherwise.
pub const DEFAULT_MAX_OUTPUT_TOKENS: i64 = 4096;

/// What the budget is worked out from.
pub struct Input<'a> {
    pub model_id: &'a str,
    pub model_name: &'a str,
    /// The channel's setting, or the default; 0 or less means none.
    pub configured_max_tokens: i64,
    pub configured_from_channel: bool,
    pub context_window: i64,
    /// The prompt's size by the (anchored) estimate; 0 when unknown.
    pub estimated_prompt_tokens: i64,
    pub thinking_effort: &'a str,
    pub recovery_floor: i64,
}

/// The budget and what it was worked out from.
#[derive(Debug, PartialEq, Eq)]
pub struct Budget {
    pub max_tokens: i64,
    pub remaining_tokens: i64,
    pub thinking_enabled: bool,
    pub catalog_model_key: String,
    pub catalog_max_output_tokens: i64,
    pub catalog_supports_thinking: bool,
}

/// A thinking effort by its standard name, or "" if it is not one.
pub fn normalize_thinking_effort(raw: &str) -> &'static str {
    match lower(raw.trim()).as_str() {
        "disabled" | "disable" | "off" | "none" | "false" | "no" | "0" => "disabled",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "very_high" | "very-high" | "veryhigh" | "x-high" | "extra_high"
        | "extra-high" | "extrahigh" => "xhigh",
        "max" | "maximum" => "max",
        _ => "",
    }
}

fn supports_thinking(model: &str) -> Option<bool> {
    let found = modelcontext::lookup(model.to_owned()).ok()?;
    let capability = found.get("Capability")?;
    if capability.is_null() {
        return None;
    }
    Some(capability["SupportsThinking"].as_bool().unwrap_or(false))
}

pub fn resolve(input: &Input) -> Budget {
    let mut request_max = input.configured_max_tokens;
    if request_max <= 0 {
        request_max = DEFAULT_MAX_OUTPUT_TOKENS;
    }
    // The display name is what the catalog knows; the id may be a hash.
    let key = match input.model_name.trim() {
        "" => input.model_id.trim(),
        name => name,
    };
    let catalog_key_max = modelcontext::max_output_tokens(key.to_owned()).unwrap_or(0);
    let mut catalog_max = catalog_key_max;
    let mut catalog_thinking = supports_thinking(key).unwrap_or(false);
    if catalog_max <= 0 {
        catalog_max = modelcontext::max_output_tokens(input.model_id.to_owned()).unwrap_or(0);
        if let Some(found) = supports_thinking(input.model_id) {
            catalog_thinking = found;
        }
    }
    let effort = normalize_thinking_effort(input.thinking_effort);
    let thinking_enabled = effort != "disabled" && (!effort.is_empty() || catalog_thinking);
    // Thinking counts against the limit, so a default that suits plain
    // answers is used up before anything shows. Raise it to what the model
    // can give, unless the channel said what it wants.
    if thinking_enabled
        && !input.configured_from_channel
        && catalog_max > 0
        && request_max < catalog_max
    {
        request_max = catalog_max;
    }
    if input.recovery_floor > 0 && input.recovery_floor > request_max {
        request_max = input.recovery_floor;
    }
    if catalog_max > 0 && catalog_max < request_max {
        request_max = catalog_max;
    }
    let mut remaining = 0;
    if input.context_window > 0 && input.estimated_prompt_tokens > 0 {
        remaining = input.context_window - input.estimated_prompt_tokens;
        let allowed = (remaining - OUTPUT_SAFETY_TOKENS).max(1);
        if allowed < request_max {
            request_max = allowed;
        }
    }
    Budget {
        max_tokens: request_max.max(1),
        remaining_tokens: remaining,
        thinking_enabled,
        catalog_model_key: key.to_owned(),
        catalog_max_output_tokens: catalog_key_max,
        catalog_supports_thinking: catalog_thinking,
    }
}

/// Whether the request, with its answer and the safety margin, fits the
/// window; otherwise the message of the error that ends the turn.
pub fn validate_request(
    window: i64,
    estimated_prompt_tokens: i64,
    max_tokens: i64,
) -> Result<(), String> {
    if window <= 0 || estimated_prompt_tokens <= 0 {
        return Ok(());
    }
    let max_tokens = max_tokens.max(1);
    if estimated_prompt_tokens + max_tokens + OUTPUT_SAFETY_TOKENS <= window {
        return Ok(());
    }
    Err(format!(
        "provider request exceeds context window after compaction (input={estimated_prompt_tokens} output={max_tokens} safety={OUTPUT_SAFETY_TOKENS} window={window})"
    ))
}
