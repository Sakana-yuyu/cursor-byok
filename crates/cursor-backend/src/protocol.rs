//! Messages the client sends up through `BidiAppend` (Go
//! `backend/agent/protocol`).

use cursor_proto::agent::v1::{AgentClientMessage, agent_client_message::Message as Payload};
use cursor_proto::aiserver::v1::{BidiAppendRequest, BidiRequestId};
use prost::Message as _;

/// The request id of an append, without surrounding space. Empty when absent.
pub fn append_request_id(request: &BidiAppendRequest) -> &str {
    request.request_id.as_ref().map_or("", bidi_request_id)
}

pub fn bidi_request_id(id: &BidiRequestId) -> &str {
    id.request_id.trim()
}

/// Why an append could not be read.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("bidi append data is not valid hex: {0}")]
    Hex(String),
    #[error("bidi append data and data_binary conflict")]
    Conflict,
    #[error("decode agent client message failed: {reason}")]
    Message {
        reason: prost::DecodeError,
        /// The bytes that did not decode, for the debug log.
        payload_hex: String,
    },
}

/// One decoded append.
#[derive(Debug, Default, PartialEq)]
pub struct Appended {
    /// Absent when the append carries no bytes.
    pub message: Option<AgentClientMessage>,
    /// The bytes as lowercase hex, whichever field they arrived in.
    pub payload_hex: String,
}

/// Reads the message an append carries, in the legacy hex `data` field or in
/// `data_binary`. When both are set they must hold the same bytes.
pub fn decode_append(data: &str, data_binary: &[u8]) -> Result<Appended, DecodeError> {
    let from_hex = decode_hex(data.trim())?;
    let payload = match (from_hex.is_empty(), data_binary.is_empty()) {
        (false, false) if from_hex != data_binary => return Err(DecodeError::Conflict),
        (_, false) => data_binary,
        _ => &from_hex,
    };
    let payload_hex = hex::encode(payload);
    if payload.is_empty() {
        return Ok(Appended::default());
    }
    match AgentClientMessage::decode(payload) {
        Ok(message) => Ok(Appended {
            message: Some(message),
            payload_hex,
        }),
        Err(reason) => Err(DecodeError::Message {
            reason,
            payload_hex,
        }),
    }
}

/// What the debug log records for an append, without decoding it.
pub fn append_debug_data(data: &str, data_binary: &[u8]) -> String {
    if data_binary.is_empty() {
        data.trim().to_owned()
    } else {
        hex::encode(data_binary)
    }
}

/// The name of the branch a message carries, or "" for none.
pub fn message_kind(message: &AgentClientMessage) -> &'static str {
    match message.message {
        Some(Payload::RunRequest(_)) => "run_request",
        Some(Payload::PrewarmRequest(_)) => "prewarm_request",
        Some(Payload::ConversationAction(_)) => "conversation_action",
        Some(Payload::ExecClientMessage(_)) => "exec_client_message",
        Some(Payload::InteractionResponse(_)) => "interaction_response",
        Some(Payload::ExecClientControlMessage(_)) => "exec_client_control_message",
        Some(Payload::ClientHeartbeat(_)) => "client_heartbeat",
        Some(Payload::KvClientMessage(_)) => "kv_client_message",
        None => "",
    }
}

/// Decodes hex and words failures as Go's `encoding/hex` does; the message
/// reaches the client.
fn decode_hex(text: &str) -> Result<Vec<u8>, DecodeError> {
    hex::decode(text).map_err(|_| {
        let bytes = text.as_bytes();
        // Go checks pair by pair, so a bad byte is reported before an odd length.
        let Some(&bad) = bytes.iter().find(|byte| !byte.is_ascii_hexdigit()) else {
            return DecodeError::Hex("encoding/hex: odd length hex string".into());
        };
        // The first such byte of a string is ASCII or starts a UTF-8 sequence,
        // and every byte that can start one is printable as Latin-1.
        let printable = matches!(bad, 0x20..=0x7e | 0x80..);
        let shown = if printable {
            format!(" '{}'", char::from(bad))
        } else {
            String::new()
        };
        DecodeError::Hex(format!("encoding/hex: invalid byte: U+{bad:04X}{shown}"))
    })
}
