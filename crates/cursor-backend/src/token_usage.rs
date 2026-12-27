//! What a provider call used and how that is kept: the figures of one call,
//! the status and error code of its record, the ids of the records, and the
//! conversation's auto-compaction state (Go `token_usage.go`).

use time::format_description::well_known::Rfc3339;

use crate::cancel::first_non_empty;
use crate::history::{ConversationFile, Timestamp};
use crate::recovery::COMPACTION_AUTO_RESERVE_TOKENS;
use crate::usage_store::{Event, KIND_PROVIDER};

/// Used when neither the conversation nor the model says how large the window is.
pub const DEFAULT_RESOLVED_CONTEXT_WINDOW_TOKENS: i64 = 200_000;
/// The `degraded` value of a call that got a made-up shell result.
pub const DEGRADED_SYNTHETIC_SHELL_RESULT: &str = "synthetic_shell_result";

/// The figures and labels of one provider call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnUsage {
    pub provider: String,
    pub model: String,
    pub role: String,
    pub parent_model: String,
    pub logical_model: String,
    pub provider_model: String,
    pub model_group_id: String,
    pub task_id: String,
    pub execution_mode: String,
    pub supervisor_model: String,
    pub reviewer_model: String,
    pub base_url: String,
    pub group_name: String,
    pub error_code: String,
    pub degraded: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub usage_present: bool,
    pub cache_read_present: bool,
    pub cache_write_present: bool,
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

impl TurnUsage {
    pub fn has_any(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
    }

    pub fn cache_usage_complete(&self) -> bool {
        self.cache_read_present && self.cache_write_present
    }

    /// Everything sent to the model: fresh input plus both cache figures.
    pub fn prompt_tokens_total(&self) -> i64 {
        non_negative(self.input_tokens)
            + non_negative(self.cache_read_tokens)
            + non_negative(self.cache_write_tokens)
    }

    pub fn request_tokens_total(&self) -> i64 {
        self.prompt_tokens_total() + non_negative(self.output_tokens)
    }
}

pub fn clamp_to_u32(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

pub fn max_positive(values: &[i64]) -> i64 {
    values.iter().copied().fold(0, i64::max)
}

/// The status of a finished turn: only `completed` is told apart.
pub fn normalize_turn_status(status: &str) -> String {
    status.trim().to_owned()
}

/// The status of a provider call record, as the front end knows it.
pub fn normalize_provider_status(status: &str, usage_present: bool) -> String {
    match status.trim() {
        "" if usage_present => "completed".into(),
        "" => "no_usage".into(),
        other => other.to_owned(),
    }
}

/// The number after `status=` in a message, or 0.
pub fn parse_error_status(message: &str) -> i64 {
    let Some(index) = message.find("status=") else {
        return 0;
    };
    let rest = &message[index + "status=".len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return 0;
    }
    rest[..digits].parse().unwrap_or(0)
}

/// The error code shown for a failed call, taken from its text.
pub fn extract_error_code(error_text: &str) -> String {
    let code = parse_error_status(error_text.trim());
    if code > 0 {
        code.to_string()
    } else {
        String::new()
    }
}

/// The error code of a failure: its HTTP status, a `status=` in its text, or
/// the code of a terminal error, in that order.
pub fn extract_error_code_from_cause(
    http_status: Option<i64>,
    message: &str,
    terminal_code: Option<&str>,
) -> String {
    if let Some(status) = http_status.filter(|status| *status > 0) {
        return status.to_string();
    }
    let code = parse_error_status(message);
    if code > 0 {
        return code.to_string();
    }
    terminal_code.map(str::trim).unwrap_or_default().to_owned()
}

/// The id of the record of a finished turn.
pub fn turn_event_id(conversation_id: &str, turn_seq: i64, request_id: &str) -> String {
    let conversation_id = conversation_id.trim();
    if !conversation_id.is_empty() && turn_seq > 0 {
        return format!("turn::{conversation_id}::{turn_seq}");
    }
    format!("turn::{}", request_id.trim())
}

/// The id of the record of one call of a request.
pub fn event_id(request_id: &str, model_call_id: &str) -> String {
    let request_id = request_id.trim();
    let model_call_id = model_call_id.trim();
    if model_call_id.is_empty() || model_call_id == request_id {
        return request_id.to_owned();
    }
    format!("{request_id}::{model_call_id}")
}

/// The record of a provider call that belongs to no conversation; none when
/// there is no request id.
pub fn standalone_event(
    request_id: &str,
    model_call_id: &str,
    status: &str,
    usage: &TurnUsage,
    error_text: &str,
    at: Timestamp,
) -> Option<Event> {
    if request_id.trim().is_empty() {
        return None;
    }
    let role = first_non_empty([usage.role.as_str(), "parent"]);
    let logical_model = first_non_empty([usage.logical_model.as_str(), usage.model.as_str()]);
    let provider_model = first_non_empty([
        usage.provider_model.as_str(),
        usage.model.as_str(),
        logical_model,
    ]);
    let model = first_non_empty([provider_model, logical_model]);
    let mut error_code = usage.error_code.trim().to_owned();
    if error_code.is_empty() {
        error_code = extract_error_code(error_text);
    }
    Some(Event {
        event_id: event_id(request_id, model_call_id),
        kind: KIND_PROVIDER.into(),
        status: normalize_provider_status(status, usage.usage_present),
        at,
        model: model.into(),
        role: role.into(),
        parent_model: usage.parent_model.trim().into(),
        logical_model: logical_model.into(),
        provider_model: provider_model.into(),
        model_group_id: usage.model_group_id.trim().into(),
        task_id: usage.task_id.trim().into(),
        execution_mode: usage.execution_mode.trim().into(),
        supervisor_model: usage.supervisor_model.trim().into(),
        reviewer_model: usage.reviewer_model.trim().into(),
        provider: usage.provider.trim().into(),
        base_url: usage.base_url.trim().into(),
        group_name: usage.group_name.trim().into(),
        error_code,
        degraded: usage.degraded.trim().into(),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        usage_present: usage.usage_present,
        ..Event::default()
    })
}

/// Forgets that the conversation is waiting for an automatic compaction.
pub fn clear_auto_compaction_state(conversation: &mut ConversationFile) {
    conversation.auto_compaction_pending = false;
    conversation.auto_compaction_prompt_tokens = 0;
    conversation.auto_compaction_reserve_tokens = 0;
    conversation.auto_compaction_triggered_at = String::new();
    conversation.auto_compaction_source_model_call_id = String::new();
}

/// Forgets the measured prefix once the history it pointed into was rewritten.
pub fn clear_usage_anchor(conversation: &mut ConversationFile) {
    conversation.usage_anchor_tokens = 0;
    conversation.usage_anchor_message_count = 0;
}

/// Marks the conversation for compaction when the last prompt left less than
/// the reserve of the window free.
pub fn update_auto_compaction_state(
    conversation: &mut ConversationFile,
    prompt_tokens_total: i64,
    reserve_tokens: i64,
    model_call_id: &str,
    triggered_at: Timestamp,
) {
    if prompt_tokens_total <= 0 {
        clear_auto_compaction_state(conversation);
        return;
    }
    let mut window = i64::from(conversation.token_details_max_tokens);
    if window <= 0 {
        window = DEFAULT_RESOLVED_CONTEXT_WINDOW_TOKENS;
    }
    let reserve = if reserve_tokens <= 0 {
        COMPACTION_AUTO_RESERVE_TOKENS
    } else {
        reserve_tokens
    };
    if window - prompt_tokens_total > reserve {
        clear_auto_compaction_state(conversation);
        return;
    }
    conversation.auto_compaction_pending = true;
    conversation.auto_compaction_prompt_tokens = prompt_tokens_total;
    conversation.auto_compaction_reserve_tokens = reserve;
    conversation.auto_compaction_triggered_at = triggered_at
        .0
        .to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default();
    conversation.auto_compaction_source_model_call_id = model_call_id.trim().to_owned();
}

/// What a call's figures change on the conversation (the body of Go
/// `updateConversationTokenState`'s update closure).
pub struct TokenStateUpdate<'a> {
    pub usage: &'a TurnUsage,
    /// Messages in the prompt that was measured; 0 for a side request.
    pub anchor_count: i64,
    /// The window of the model, used when the conversation has none yet.
    pub context_window_tokens: u32,
    pub finalize_auto_compaction: bool,
    pub reserve_tokens: i64,
    pub model_call_id: &'a str,
    pub now: Timestamp,
}

pub fn apply_token_state(conversation: &mut ConversationFile, update: &TokenStateUpdate<'_>) {
    let prompt = update.usage.prompt_tokens_total();
    if prompt > 0 {
        conversation.token_details_used_tokens = clamp_to_u32(prompt);
    }
    if update.anchor_count > 0 && prompt > 0 {
        conversation.usage_anchor_tokens = clamp_to_u32(prompt);
        conversation.usage_anchor_message_count = update.anchor_count;
    }
    if conversation.token_details_max_tokens == 0 {
        conversation.token_details_max_tokens = update.context_window_tokens;
    }
    if update.finalize_auto_compaction {
        update_auto_compaction_state(
            conversation,
            update.usage.request_tokens_total(),
            update.reserve_tokens,
            update.model_call_id,
            update.now,
        );
    }
}
