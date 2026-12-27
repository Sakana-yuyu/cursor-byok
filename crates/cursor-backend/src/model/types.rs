//! Provider-neutral requests and events shared by the adapters.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub content_parts: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub name: String,
    pub reasoning_content: String,
    pub reasoning_signature: String,
    /// Which provider produced the signature.
    pub reasoning_signature_source: String,
    /// The Responses reasoning item, replayed as it was received.
    pub openai_responses_reasoning_id: String,
    pub openai_responses_reasoning_status: String,
    pub openai_responses_reasoning_summary: serde_json::Value,
}

impl Message {
    /// The message as plain text.
    pub fn text(&self) -> String {
        if !self.content.is_empty() {
            return self.content.clone();
        }
        self.content_parts
            .iter()
            .filter(|part| part.kind() == "text" && !part.text.trim().is_empty())
            .map(|part| part.text.as_str())
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContentPart {
    #[serde(rename = "type")]
    pub part_type: String,
    pub text: String,
    pub image: Option<ImageContent>,
}

impl ContentPart {
    /// `text`, `image`, or whatever unsupported type was given.
    pub fn kind(&self) -> String {
        match self.part_type.trim().to_lowercase().as_str() {
            "" => "text".into(),
            other => other.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageContent {
    pub mime_type: String,
    pub path: String,
    /// Base64 in JSON, as Go encodes byte slices.
    #[serde(with = "base64_bytes")]
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCall {
    pub id: String,
    /// The call's place in its message, kept in stored history.
    pub index: i64,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: ToolFunction,
    /// The provider's own ID, replayed to providers that require it.
    pub openai_responses_call_id: String,
    pub openai_responses_id: String,
    pub openai_responses_status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolFunction {
    pub name: String,
    pub arguments: String,
}

/// What an adapter needs to build one request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamRequest {
    pub model_call_id: String,
    pub base_url: String,
    pub model_id: String,
    pub provider_model_id: String,
    pub reasoning_effort: String,
    pub max_tokens: i64,
    /// `disabled` turns thinking off for this request.
    pub thinking_effort: String,
    pub anthropic_thinking_effort: String,
    pub anthropic_max_tokens: i64,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params_json: String,
    pub provider: String,
    pub conversation_id: String,
    /// `chat_completions_compat` omits everything beyond the basics.
    pub openai_request_group: String,
    pub openai_service_tier: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params_json: String,
    pub fast_mode: bool,
    /// `xml_prompt` describes tools in the prompt instead of natively.
    pub tool_call_mode: String,
    /// How many non-system messages are replayed unchanged from earlier calls.
    pub stable_message_count: i64,
    pub messages: Vec<Message>,
    /// The configured ceiling on the context window; zero means none. The same
    /// goes for the two below.
    pub context_window_tokens: i64,
    pub resolved_context_window_tokens: i64,
    pub requested_context_window_tokens: i64,
    /// Above zero, the output limit is lowered to keep this much room spare.
    pub output_safety_tokens: i64,
    /// Tool descriptors as raw JSON.
    pub tools: Vec<String>,
}

impl StreamRequest {
    /// The model name to send upstream.
    pub fn upstream_model(&self) -> &str {
        match self.provider_model_id.trim() {
            "" => self.model_id.trim(),
            id => id,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    /// Whether the provider reported usage at all.
    pub present: bool,
    pub cache_read_present: bool,
    pub cache_write_tokens: i64,
    pub cache_write_present: bool,
}

/// Why a request could not be built.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PrepareError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Budget(#[from] super::budget::BudgetError),
}

impl From<String> for PrepareError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningItem {
    pub id: String,
    pub status: String,
    pub summary: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ThinkingCompleted {
        duration_ms: i32,
        /// Needed to replay the thinking to the provider that signed it.
        signature: String,
        /// No readable text arrived.
        opaque: bool,
        /// Set by the Responses protocol.
        item: Option<ReasoningItem>,
    },
    ToolCall {
        call_id: String,
        provider_call_id: String,
        name: String,
        /// Compact JSON.
        arguments: String,
        /// The provider's output item, set by the Responses protocol.
        item_id: String,
        item_status: String,
    },
    TurnFinished {
        finish_reason: String,
        usage: Usage,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    #[error("{0}")]
    Provider(String),
    #[error("provider tool admission rejected: {0}")]
    ToolAdmission(String),
    #[error("invalid provider response: {0}")]
    Decode(String),
    /// Nothing was produced, so the request can safely be sent again.
    #[error("stream ended before a terminal event (no output)")]
    EndedWithoutOutput,
    /// Output already reached the client; retrying would repeat it.
    #[error("upstream stream interrupted mid-response")]
    Interrupted,
    /// The provider reported an error after output had reached the client.
    #[error("{0}")]
    InterruptedByProvider(String),
}

mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(data: &[u8], out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&STANDARD.encode(data))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<u8>, D::Error> {
        let text = Option::<String>::deserialize(input)?.unwrap_or_default();
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}
