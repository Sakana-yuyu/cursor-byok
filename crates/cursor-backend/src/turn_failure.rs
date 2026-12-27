//! How a turn that failed is told to the history and the client (Go
//! `service_turn.go`: `normalizeStreamFailure`, `resolveTerminalCode`,
//! `formatTurnFailureCause`, and the entry and `Failure` that `failStream`
//! writes).

use serde_json::json;

use crate::app_error::{AppError, Cause, Options, classify};
use crate::broker::{Broker, BrokerError, Failure, Phase};
use crate::cancel::{first_non_empty, metadata_entry};
use crate::history::HistoryEntry;

/// The terminal code of a turn that could not fit its context after
/// compaction.
pub const COMPACTION_OVERFLOW_TERMINAL_CODE: &str = "context_overflow_after_compaction";
pub(crate) const CONTEXT_OVERFLOW_MESSAGE: &str =
    "当前输入无法安全压缩到所选上下文范围，请选择更大的 Context 档位或减少本次输入。";

/// What kind of failure a cause is, where it changes the message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Special {
    #[default]
    None,
    /// The context could not be made to fit (`ContextBudgetExceededError`).
    BudgetExceeded,
    /// The context budget or output parameters were invalid
    /// (`ContextBudgetValidationError`).
    BudgetInvalid,
}

/// Go `resolveTerminalCode`: the code given, else the one the error carries,
/// else `unknown`.
pub fn resolve_terminal_code(fallback: &str, cause_code: Option<&str>) -> String {
    let code = first_non_empty([fallback, "unknown"]);
    if code != "unknown" {
        return code.to_owned();
    }
    match cause_code.map(str::trim) {
        Some(coded) if !coded.is_empty() => coded.to_owned(),
        _ => code.to_owned(),
    }
}

/// Go `normalizeStreamFailure`.
pub fn normalize_stream_failure(
    request_id: &str,
    cause: &Cause,
    cause_code: Option<&str>,
    special: Special,
) -> AppError {
    let mut options = Options {
        trace_id: Some(request_id.trim().to_owned()),
        ..Options::default()
    };
    let overflow = resolve_terminal_code("unknown", cause_code)
        == COMPACTION_OVERFLOW_TERMINAL_CODE
        || special == Special::BudgetExceeded;
    if overflow {
        options.code = Some("configuration_invalid");
        options.kind = Some("configuration");
        options.disposition = Some("blocked");
        options.user_message = Some(CONTEXT_OVERFLOW_MESSAGE.into());
    } else if special == Special::BudgetInvalid {
        options.code = Some("configuration_invalid");
        options.kind = Some("configuration");
        options.disposition = Some("blocked");
        options.user_message = Some("上下文预算或输出参数无效，请检查模型与渠道配置。".into());
    }
    classify("forwarder.stream", cause, &options)
}

/// Go `formatTurnFailureCause`: one line, at most 480 bytes, for the log.
pub fn format_cause(cause: &str) -> String {
    let mut text = cause.trim().replace("\r\n", " ").replace(['\n', '\t'], " ");
    if text.len() > 480 {
        let mut end = 480;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...(truncated)");
    }
    text
}

/// The entry `failStream` writes: a `failed` metadata record, or
/// `provider_error` when the provider ended the turn.
pub fn failure_entry(
    turn_seq: i64,
    request_id: &str,
    provider_terminal: bool,
    resolved_code: &str,
    error: &AppError,
    retry_attempt: i64,
) -> HistoryEntry {
    let kind = if provider_terminal || resolved_code == "provider_error" {
        "provider_error"
    } else {
        "failed"
    };
    metadata_entry(
        turn_seq,
        request_id,
        kind,
        &json!({
            "error": error.user_message,
            "error_code": error.code,
            "disposition": error.disposition,
            "trace_id": error.trace_id,
            "retry_attempt": retry_attempt,
        }),
    )
}

/// What the client is told when the stream fails.
pub fn terminal_failure(resolved_code: &str, error: &AppError, retry_attempts: i64) -> Failure {
    Failure {
        code: resolved_code.to_owned(),
        message: error.user_message.clone(),
        trace_id: error.trace_id.clone(),
        app_error_code: error.code.to_owned(),
        disposition: error.disposition.to_owned(),
        retry_attempts,
    }
}

/// Go `failStreamIfNonTerminal`: fails the stream unless it is over already.
/// Returns whether it failed it.
pub fn fail_if_non_terminal(
    broker: &Broker,
    request_id: &str,
    failure: Failure,
) -> Result<bool, BrokerError> {
    match broker.with(request_id, |s| s.status.is_terminal()) {
        None | Some(true) => return Ok(false),
        Some(false) => {}
    }
    broker.set_phase(request_id, Phase::Failed);
    broker.fail_with(request_id, failure)?;
    Ok(true)
}
