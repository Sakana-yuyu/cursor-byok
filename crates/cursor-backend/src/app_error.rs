//! The small error contract the runtime layers share (Go `internal/apperror`):
//! what an error is called, how it is classified, and what a user may be told
//! of it. Go inspects the error chain; here the chain is given as the facts
//! it would have shown.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// What is known of an error's chain.
#[derive(Clone, Debug, Default)]
pub struct Cause {
    /// The error's text.
    pub text: String,
    /// `context.Canceled` is in the chain.
    pub canceled: bool,
    /// `context.DeadlineExceeded` is in the chain.
    pub deadline_exceeded: bool,
    /// A network error is in the chain, and whether it timed out.
    pub net_timeout: Option<bool>,
    /// An HTTP status the error carries.
    pub status: Option<i64>,
    pub retry_after: Option<Duration>,
}

/// Go `AppError` (without the cause itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppError {
    pub operation: String,
    pub code: &'static str,
    pub kind: &'static str,
    pub disposition: &'static str,
    pub retry_after: Duration,
    pub user_message: String,
    pub technical_message: String,
    pub trace_id: String,
    pub status: i64,
}

impl AppError {
    /// Go `Error()`: the technical message, else the user's.
    pub fn message(&self) -> &str {
        if self.technical_message.is_empty() {
            &self.user_message
        } else {
            &self.technical_message
        }
    }
}

/// Overrides given to [`classify`] (Go `Option`s).
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub trace_id: Option<String>,
    pub code: Option<&'static str>,
    pub kind: Option<&'static str>,
    pub disposition: Option<&'static str>,
    pub user_message: Option<String>,
}

/// Go `Classify`.
pub fn classify(operation: &str, cause: &Cause, options: &Options) -> AppError {
    let mut result = classify_cause(operation.trim(), cause);
    result.trace_id = options
        .trace_id
        .as_deref()
        .map(sanitize_trace_id)
        .unwrap_or_default();
    if let Some(code) = options.code.filter(|c| !c.is_empty()) {
        result.code = code;
    }
    if let Some(kind) = options.kind.filter(|k| !k.is_empty()) {
        result.kind = kind;
    }
    if let Some(disposition) = options.disposition.filter(|d| !d.is_empty()) {
        result.disposition = disposition;
    }
    if let Some(message) = &options.user_message {
        let message = message.trim();
        if !message.is_empty() {
            result.user_message = message.to_owned();
        }
    }
    result
}

fn make(
    operation: &str,
    code: &'static str,
    kind: &'static str,
    disposition: &'static str,
    user_message: &str,
    cause: &Cause,
) -> AppError {
    AppError {
        operation: operation.to_owned(),
        code,
        kind,
        disposition,
        retry_after: Duration::ZERO,
        user_message: user_message.to_owned(),
        technical_message: safe_technical_message(&cause.text),
        trace_id: String::new(),
        status: cause.status.unwrap_or(0),
    }
}

fn classify_cause(operation: &str, cause: &Cause) -> AppError {
    const TIMEOUT: &str = "请求超时，正在准备恢复";
    if cause.canceled {
        return make(
            operation,
            "canceled",
            "canceled",
            "canceled",
            "操作已取消",
            cause,
        );
    }
    if cause.deadline_exceeded {
        return make(operation, "timeout", "timeout", "retryable", TIMEOUT, cause);
    }
    if let Some(timeout) = cause.net_timeout {
        return if timeout {
            make(operation, "timeout", "timeout", "retryable", TIMEOUT, cause)
        } else {
            make(
                operation,
                "network_error",
                "network",
                "retryable",
                "暂时无法连接服务，正在准备恢复",
                cause,
            )
        };
    }
    match cause.status.unwrap_or(0) {
        401 | 402 => make(
            operation,
            "authentication_required",
            "authentication",
            "blocked",
            "密钥无效或暂无可用额度，请检查供应商配置",
            cause,
        ),
        403 => make(
            operation,
            "permission_denied",
            "permission",
            "blocked",
            "当前密钥没有访问权限，请检查供应商配置",
            cause,
        ),
        404 => make(
            operation,
            "resource_not_found",
            "configuration",
            "blocked",
            "模型或接口地址不存在，请检查配置",
            cause,
        ),
        408 => make(operation, "timeout", "timeout", "retryable", TIMEOUT, cause),
        429 => {
            let mut result = make(
                operation,
                "rate_limited",
                "rate_limit",
                "retryable",
                "请求过于频繁，稍后会自动重试",
                cause,
            );
            result.retry_after = cause.retry_after.unwrap_or(Duration::ZERO);
            result
        }
        500 | 502 | 503 | 504 | 524 => make(
            operation,
            "provider_unavailable",
            "provider",
            "retryable",
            "供应商暂时不可用，正在准备恢复",
            cause,
        ),
        400 => make(
            operation,
            "configuration_invalid",
            "configuration",
            "blocked",
            "请求参数或模型配置不正确，请检查配置",
            cause,
        ),
        _ => make(
            operation,
            "internal_error",
            "internal",
            "fatal",
            "服务发生异常，请重试或导出诊断信息",
            cause,
        ),
    }
}

// Go's `\s` is `[\t\n\f\r ]`.
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(api[_-]?key|token|password|secret)=([^\t\n\f\r &]+)").expect("pattern")
});
static URL_QUERY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(https?://[^\t\n\f\r ?]+)\?[^\t\n\f\r ]+").expect("pattern"));

/// Go `safeTechnicalMessage`: trimmed, credentials and URL queries hidden,
/// cut at 1024 bytes.
pub fn safe_technical_message(text: &str) -> String {
    let message = text.trim();
    let message = CREDENTIAL.replace_all(message, "${1}=[REDACTED]");
    let message = URL_QUERY.replace_all(&message, "${1}?[REDACTED]");
    if message.len() > 1024 {
        let mut end = 1024;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        return format!("{}…", &message[..end]);
    }
    message.into_owned()
}

/// Go `sanitizeTraceID`: at most 128 bytes of letters, digits and `._:-`,
/// else nothing.
pub fn sanitize_trace_id(trace_id: &str) -> String {
    let trace_id = trace_id.trim();
    if trace_id.len() > 128 {
        // Go cuts the string at 128 bytes and returns it as is.
        let mut end = 128;
        while !trace_id.is_char_boundary(end) {
            end -= 1;
        }
        return trace_id[..end].to_owned();
    }
    if trace_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
    {
        trace_id.to_owned()
    } else {
        String::new()
    }
}
