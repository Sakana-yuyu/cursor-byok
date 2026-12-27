//! Sends a request to its provider and forwards what comes back.
//!
//! A request is sent again only while nothing has reached the caller: repeating
//! one after that would duplicate output or run a tool twice.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use cursor_core::modelchannel;
use cursor_platform::netproxy::Resolver;
use flate2::Compression;
use flate2::write::GzEncoder;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout_at};

use super::admission::ToolAdmission;
use super::budget::{self, BudgetError};
use super::types::PrepareError;
use super::types::{ModelEvent, StreamError, StreamRequest};
use super::{anthropic, gemini, openai_chat, openai_responses};

const USER_AGENT: &str = "claude-cli/2.1.177 (external, cli)";
const MAX_RECONNECTS: u32 = 2;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(200);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const MIN_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LINE: usize = 64 * 1024 * 1024;
const MAX_ERROR_BODY: usize = 8192;
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Tools the provider runs itself; a dropped connection may leave them done.
const HOSTED_TOOLS: [&str; 19] = [
    "web_search",
    "web_search_preview",
    "web_search_2024_06_17",
    "web_search_2025_03_11",
    "hosted_web_search",
    "image_generation",
    "image",
    "image_gen",
    "gpt_image",
    "computer",
    "computer_use",
    "computer_use_preview",
    "computer_2024_09_13",
    "computer_2025_01_14",
    "computer_2025_03_11",
    "code_interpreter",
    "container",
    "hosted",
    "browser",
];

/// Where a request goes and how it authenticates.
#[derive(Clone, Default)]
pub struct Channel {
    pub api_key: String,
    pub custom_headers_enabled: bool,
    pub custom_headers_json: String,
    pub anthropic_auth_mode: String,
    pub compatibility_kind: String,
    pub openai_endpoint: String,
    pub protocol_mode: String,
    pub protocol_group: String,
}

// The key and the headers are secrets: never print them.
impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel")
            .field("openai_endpoint", &self.openai_endpoint)
            .field("protocol_group", &self.protocol_group)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// The longest wait without new content.
    pub idle: Duration,
    /// The longest wait for the next piece of the response.
    pub chunk: Duration,
}

impl Timeouts {
    /// `configured` of zero means the default.
    pub fn for_idle(configured: Duration) -> Self {
        let idle = if configured.is_zero() {
            DEFAULT_IDLE_TIMEOUT
        } else {
            configured.max(MIN_IDLE_TIMEOUT)
        };
        Self {
            idle,
            chunk: (idle / 4).max(MIN_CHUNK_TIMEOUT),
        }
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self::for_idle(Duration::ZERO)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// The request could not be built.
    #[error("{0}")]
    Request(String),
    #[error(transparent)]
    Budget(#[from] BudgetError),
    /// The provider refused it.
    #[error("{message}")]
    Status {
        status: u16,
        message: String,
        body: String,
        retry_after: Option<Duration>,
    },
    #[error("{0}")]
    Transport(String),
    #[error("provider stream idle timeout after {}s without effective content", .0.as_secs())]
    IdleTimeout(Duration),
    #[error(transparent)]
    Stream(#[from] StreamError),
    #[error("request is not replay-safe; automatic retry skipped (hosted tool {tool}): {source}")]
    ReplayUnsafe {
        tool: String,
        source: Box<SendError>,
    },
    #[error("stream reconnect exhausted after {MAX_RECONNECTS} attempts: {0}")]
    ReconnectsExhausted(Box<SendError>),
    /// Output already reached the caller, so the turn must not be retried.
    #[error(
        "upstream stream interrupted mid-response (already forwarded partial content, \
         will not reconnect to avoid duplicates): {0}"
    )]
    Interrupted(Box<SendError>),
}

impl SendError {
    fn is_dropped_connection(&self) -> bool {
        matches!(
            self,
            Self::Transport(_) | Self::Stream(StreamError::EndedWithoutOutput)
        )
    }
}

enum Parser {
    Chat(openai_chat::StreamParser),
    Responses(openai_responses::StreamParser),
    Anthropic(anthropic::StreamParser),
    Gemini(gemini::StreamParser),
}

macro_rules! each_parser {
    ($self:expr, $parser:ident => $body:expr) => {
        match $self {
            Parser::Chat($parser) => $body,
            Parser::Responses($parser) => $body,
            Parser::Anthropic($parser) => $body,
            Parser::Gemini($parser) => $body,
        }
    };
}

impl Parser {
    fn push_line(&mut self, line: &str) -> Result<Vec<ModelEvent>, StreamError> {
        each_parser!(self, parser => parser.push_line(line))
    }

    fn finish(self) -> Result<Vec<ModelEvent>, StreamError> {
        each_parser!(self, parser => parser.finish())
    }

    fn is_done(&self) -> bool {
        match self {
            Parser::Chat(parser) => parser.is_done(),
            Parser::Responses(parser) => parser.is_done(),
            Parser::Anthropic(parser) => parser.is_done(),
            // Ends with the connection.
            Parser::Gemini(_) => false,
        }
    }

    /// Whether content arrived that has not become an event yet.
    fn take_progress(&mut self) -> bool {
        match self {
            Parser::Chat(parser) => parser.take_progress(),
            Parser::Responses(parser) => parser.take_progress(),
            Parser::Anthropic(parser) => parser.take_progress(),
            Parser::Gemini(_) => false,
        }
    }
}

/// One built request.
struct Outgoing {
    url: String,
    headers: HeaderMap,
    body: String,
    admission: ToolAdmission,
    /// Tool names to read out of the text, in XML mode.
    xml_tools: Option<Vec<String>>,
    protocol: Protocol,
}

#[derive(Clone, Copy)]
enum Protocol {
    Chat { deepseek: bool },
    Responses { allow_eof_fallback: bool },
    Anthropic,
    Gemini,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Self::Chat { .. } | Self::Responses { .. } => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    fn parser(
        self,
        model_call_id: &str,
        admission: ToolAdmission,
        xml_tools: Option<Vec<String>>,
    ) -> Parser {
        match self {
            Self::Chat { deepseek } => {
                let parser = openai_chat::StreamParser::new(model_call_id, admission, deepseek);
                Parser::Chat(match xml_tools {
                    Some(tools) => parser.with_xml_tools(tools),
                    None => parser,
                })
            }
            Self::Responses { allow_eof_fallback } => Parser::Responses(
                openai_responses::StreamParser::new(model_call_id, admission, allow_eof_fallback),
            ),
            Self::Anthropic => {
                Parser::Anthropic(anthropic::StreamParser::new(model_call_id, admission))
            }
            Self::Gemini => Parser::Gemini(gemini::StreamParser::new(model_call_id, admission)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
}

impl Client {
    /// Follows the system and environment proxy settings.
    pub fn new(resolver: Arc<Resolver>) -> Result<Self, reqwest::Error> {
        Self::build(
            reqwest::Client::builder()
                .proxy(reqwest::Proxy::custom(move |url| resolver.proxy_for(url))),
        )
    }

    /// Connects directly.
    pub fn direct() -> Result<Self, reqwest::Error> {
        Self::build(reqwest::Client::builder().no_proxy())
    }

    #[allow(deprecated)]
    fn build(builder: reqwest::ClientBuilder) -> Result<Self, reqwest::Error> {
        // The first installer wins; any provider already present is equally fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Ok(Self {
            http: builder.connect_timeout(Duration::from_secs(30)).build()?,
        })
    }

    /// Streams one model turn into `sink`. Dropping the future cancels it.
    pub async fn stream(
        &self,
        request: &StreamRequest,
        channel: &Channel,
        timeouts: Timeouts,
        mut sink: impl FnMut(ModelEvent),
    ) -> Result<(), SendError> {
        let mut request = request.clone();
        budget::fit_request(&mut request)?;
        let request = &request;
        let manual_cache_key = has_explicit_cache_key(request);
        let mut cache_key_limit = None;
        let mut outgoing = build(request, channel, cache_key_limit)?;
        let mut reconnects = 0;
        loop {
            let mut emitted = false;
            let result = self
                .attempt(&request.model_call_id, &outgoing, timeouts, &mut |event| {
                    emitted = true;
                    sink(event);
                })
                .await;
            let Err(error) = result else {
                return Ok(());
            };
            if emitted {
                return Err(SendError::Interrupted(error.into()));
            }
            // Relays may cap the generated cache key below the official limit.
            if cache_key_limit.is_none()
                && !manual_cache_key
                && outgoing.protocol.name() == "openai"
                && let Some(limit) = cache_key_maximum(&error)
            {
                cache_key_limit = Some(limit);
                outgoing = build(request, channel, cache_key_limit)?;
                continue;
            }
            if !error.is_dropped_connection() {
                return Err(error);
            }
            if let Some(tool) = hosted_tool(&request.tools) {
                return Err(SendError::ReplayUnsafe {
                    tool,
                    source: error.into(),
                });
            }
            reconnects += 1;
            if reconnects > MAX_RECONNECTS {
                return Err(SendError::ReconnectsExhausted(error.into()));
            }
            sleep(RETRY_BASE_DELAY * (1 << (reconnects - 1))).await;
        }
    }

    async fn attempt(
        &self,
        model_call_id: &str,
        outgoing: &Outgoing,
        timeouts: Timeouts,
        sink: &mut impl FnMut(ModelEvent),
    ) -> Result<(), SendError> {
        let idle = || SendError::IdleTimeout(timeouts.idle);
        let mut idle_deadline = Instant::now() + timeouts.idle;
        let post = |body: Vec<u8>, gzip: bool| {
            let mut headers = outgoing.headers.clone();
            if gzip {
                headers.insert("content-encoding", HeaderValue::from_static("gzip"));
            }
            self.http
                .post(&outgoing.url)
                .headers(headers)
                .body(body)
                .send()
        };
        let mut response = timeout_at(idle_deadline, post(outgoing.body.clone().into(), false))
            .await
            .map_err(|_| idle())?
            .map_err(transport)?;
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
            let compressed = gzip(&outgoing.body)?;
            response = timeout_at(idle_deadline, post(compressed, true))
                .await
                .map_err(|_| idle())?
                .map_err(transport)?;
        }
        if !response.status().is_success() {
            return Err(status_error(outgoing.protocol.name(), response).await);
        }

        let mut parser = outgoing.protocol.parser(
            model_call_id,
            outgoing.admission.clone(),
            outgoing.xml_tools.clone(),
        );
        let mut buffer: Vec<u8> = Vec::new();
        'read: while !parser.is_done() {
            let chunk_deadline = Instant::now() + timeouts.chunk;
            let chunk = match timeout_at(idle_deadline.min(chunk_deadline), response.chunk()).await
            {
                Ok(chunk) => chunk.map_err(transport)?,
                Err(_) if Instant::now() >= idle_deadline => return Err(idle()),
                Err(_) => return Err(SendError::Transport("read timed out".into())),
            };
            let ended = chunk.is_none();
            // A last line without a newline still counts.
            buffer.extend_from_slice(chunk.as_deref().unwrap_or(b"\n"));
            let mut consumed = 0;
            while let Some(length) = buffer[consumed..].iter().position(|&byte| byte == b'\n') {
                let line = &buffer[consumed..consumed + length];
                consumed += length + 1;
                let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
                let events = parser.push_line(&line)?;
                if !events.is_empty() || parser.take_progress() {
                    idle_deadline = Instant::now() + timeouts.idle;
                }
                events.into_iter().for_each(&mut *sink);
                if parser.is_done() {
                    break 'read;
                }
            }
            buffer.drain(..consumed);
            if buffer.len() > MAX_LINE {
                return Err(SendError::Transport(
                    "provider sent an oversized line".into(),
                ));
            }
            if ended {
                break;
            }
        }
        parser.finish()?.into_iter().for_each(sink);
        Ok(())
    }
}

fn transport(error: reqwest::Error) -> SendError {
    // The URL can carry credentials.
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    SendError::Transport(message)
}

fn gzip(body: &str) -> Result<Vec<u8>, SendError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(body.as_bytes())
        .and_then(|()| encoder.finish())
        .map_err(|e| SendError::Request(format!("compress request failed: {e}")))
}

impl From<PrepareError> for SendError {
    fn from(error: PrepareError) -> Self {
        match error {
            PrepareError::Invalid(message) => Self::Request(message),
            PrepareError::Budget(error) => Self::Budget(error),
        }
    }
}

fn build(
    request: &StreamRequest,
    channel: &Channel,
    cache_key_limit: Option<usize>,
) -> Result<Outgoing, SendError> {
    let provider = request.provider.trim().to_lowercase();
    let provider = provider.as_str();
    if !matches!(provider, "openai" | "anthropic" | "gemini") {
        return Err(SendError::Request(format!(
            "unsupported provider: {provider}"
        )));
    }
    let base_url = request.base_url.trim().trim_end_matches('/');
    let api_key = channel.api_key.trim();
    let model = request.upstream_model().trim();
    for (value, what) in [
        (base_url, "base url"),
        (api_key, "api key"),
        (model, "model id"),
    ] {
        if value.is_empty() {
            return Err(SendError::Request(format!("{provider} {what} is empty")));
        }
    }
    let group = match channel.protocol_group.trim() {
        "" => request.openai_request_group.trim(),
        group => group,
    };
    let plan = modelchannel::resolve_transport_plan(json!({
        "Provider": provider,
        "BaseURL": base_url,
        "ModelID": model,
        "ProtocolMode": channel.protocol_mode,
        "ProtocolGroup": group,
        "OpenAIEndpoint": channel.openai_endpoint,
        "Stream": true,
    }))
    .map_err(SendError::Request)?;
    let url = plan["RequestURL"].as_str().unwrap_or_default().to_string();

    let custom = custom_headers(channel)?;
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert("user-agent", HeaderValue::from_static(USER_AGENT));
    let kind = channel.compatibility_kind.as_str();
    let mut xml_tools = None;
    let (body, admission, protocol) = match provider {
        "anthropic" => {
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            if !custom.contains_key("authorization") && !custom.contains_key("x-api-key") {
                anthropic_auth(&mut headers, &url, &channel.anthropic_auth_mode, api_key)?;
            }
            let prepared = anthropic::prepare(request)?;
            (prepared.body, prepared.admission, Protocol::Anthropic)
        }
        "gemini" => {
            headers.insert("x-goog-api-key", secret(api_key)?);
            let prepared = gemini::prepare(request, kind)?;
            (prepared.body, prepared.admission, Protocol::Gemini)
        }
        _ => {
            headers.insert("authorization", secret(&format!("Bearer {api_key}"))?);
            let group = plan["ProtocolGroup"].as_str().unwrap_or_default();
            // The body builders read the group to pick their shape.
            let mut request = request.clone();
            request.openai_request_group = group.to_string();
            if group == "responses" {
                let prepared = openai_responses::prepare(&request, kind, cache_key_limit)?;
                let protocol = Protocol::Responses {
                    allow_eof_fallback: prepared.allow_eof_fallback,
                };
                (prepared.body, prepared.admission, protocol)
            } else {
                let prepared = openai_chat::prepare(&request, kind, cache_key_limit)?;
                let protocol = Protocol::Chat {
                    deepseek: prepared.deepseek,
                };
                xml_tools = prepared.xml_tools;
                (prepared.body, prepared.admission, protocol)
            }
        }
    };
    for (name, value) in &custom {
        headers.insert(name, value.clone());
    }
    Ok(Outgoing {
        url,
        headers,
        body,
        admission,
        xml_tools,
        protocol,
    })
}

fn secret(value: &str) -> Result<HeaderValue, SendError> {
    let mut value = HeaderValue::from_str(value)
        .map_err(|_| SendError::Request("api key is not a valid header value".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

fn anthropic_auth(
    headers: &mut HeaderMap,
    url: &str,
    mode: &str,
    api_key: &str,
) -> Result<(), SendError> {
    let token = modelchannel::anthropic_auth_token(api_key.to_string()).unwrap_or_default();
    if token.is_empty() {
        return Ok(());
    }
    let mut mode =
        modelchannel::normalize_anthropic_auth_mode(mode.to_string()).unwrap_or_default();
    if mode == "auto" {
        let official =
            url::Url::parse(url).is_ok_and(|url| url.host_str() == Some("api.anthropic.com"));
        mode = if official { "x_api_key" } else { "legacy_dual" }.into();
    }
    if matches!(mode.as_str(), "x_api_key" | "legacy_dual") {
        headers.insert("x-api-key", secret(&token)?);
    }
    if matches!(mode.as_str(), "bearer" | "legacy_dual") {
        headers.insert("authorization", secret(&format!("Bearer {token}"))?);
    }
    Ok(())
}

fn custom_headers(channel: &Channel) -> Result<HeaderMap, SendError> {
    let mut headers = HeaderMap::new();
    if !channel.custom_headers_enabled {
        return Ok(headers);
    }
    let text = channel.custom_headers_json.trim();
    let invalid = |detail: String| SendError::Request(format!("custom headers json {detail}"));
    if text.is_empty() {
        return Err(invalid("is empty".into()));
    }
    let values: Option<BTreeMap<String, Option<String>>> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("must be an object with string values: {e}")))?;
    let values = values.ok_or_else(|| invalid("must be an object".into()))?;
    for (name, value) in values {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid(format!("has an invalid header name: {name}")))?;
        let value = HeaderValue::from_str(value.as_deref().unwrap_or_default())
            .map_err(|_| invalid(format!("has an invalid value for {name}")))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

async fn status_error(provider: &str, mut response: reqwest::Response) -> SendError {
    let status = response.status().as_u16();
    let retry_after = retry_after(response.headers());
    let deadline = Instant::now() + ERROR_BODY_TIMEOUT;
    let mut body = Vec::new();
    let mut failure = None;
    while body.len() < MAX_ERROR_BODY {
        match timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => body.extend_from_slice(&chunk),
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                failure = Some(format!("body_read_error={}", error.without_url()));
                break;
            }
            Err(_) => {
                failure = Some("body_read_timeout".into());
                break;
            }
        }
    }
    body.truncate(MAX_ERROR_BODY);
    let body = String::from_utf8_lossy(&body).trim().to_string();
    let prefix = format!("{provider} adapter status={status}");
    let message = match failure {
        Some(failure) => format!("{prefix} {failure}"),
        None if body.is_empty() => prefix,
        None => format!(
            "{prefix} body={}",
            friendly_error(&body).unwrap_or_else(|| body.clone())
        ),
    };
    SendError::Status {
        status,
        message,
        body,
        retry_after,
    }
}

/// The `error.message` of a JSON error body.
fn friendly_error(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let message = value.get("error")?.get("message")?.as_str()?.trim();
    if message.is_empty() {
        None
    } else if message.contains("Upstream returned HTTP 400") {
        Some(
            "上游服务器返回 400 错误，可能是请求参数不符合要求。请检查模型配置或联系中转站运营者"
                .into(),
        )
    } else if message.contains("Upstream returned HTTP") {
        Some(format!("上游服务器错误: {message}"))
    } else {
        Some(message.into())
    }
}

/// `retry-after-ms`, or `Retry-After` in seconds or as a date.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    if let Some(milliseconds) = text("retry-after-ms").and_then(|v| v.parse::<u64>().ok())
        && milliseconds > 0
    {
        return Some(Duration::from_millis(milliseconds));
    }
    let raw = text("retry-after")?;
    let wait = match raw.parse::<i64>() {
        Ok(seconds) => Duration::from_secs(u64::try_from(seconds).ok()?),
        Err(_) => httpdate::parse_http_date(raw)
            .ok()?
            .duration_since(SystemTime::now())
            .ok()?,
    };
    (!wait.is_zero()).then_some(wait)
}

fn has_explicit_cache_key(request: &StreamRequest) -> bool {
    request.openai_extra_params_enabled
        && serde_json::from_str::<Value>(&request.openai_extra_params_json)
            .is_ok_and(|params| params.get("prompt_cache_key").is_some())
}

/// The length limit named by a 400 about `prompt_cache_key`.
fn cache_key_maximum(error: &SendError) -> Option<usize> {
    let SendError::Status {
        status: 400,
        message,
        body,
        ..
    } = error
    else {
        return None;
    };
    let text = format!("{message} {body}").to_lowercase();
    if !text.contains("prompt_cache_key") || !text.contains("length") {
        return None;
    }
    let pattern = regex::Regex::new(r"maximum\s+(?:string\s+)?length\s*(?:of|is|:)?\s*(\d+)")
        .expect("the pattern is valid");
    let limit = pattern.captures(&text)?[1].parse().ok()?;
    (limit > 0).then_some(limit)
}

pub(super) fn hosted_tool(tools: &[String]) -> Option<String> {
    tools.iter().find_map(|raw| {
        let tool: Value = serde_json::from_str(raw).ok()?;
        let text = |value: &Value| value.as_str().unwrap_or_default().trim().to_lowercase();
        let mut name = text(&tool["function"]["name"]);
        if name.is_empty() {
            name = text(&tool["type"]);
        }
        HOSTED_TOOLS.contains(&name.as_str()).then_some(name)
    })
}
