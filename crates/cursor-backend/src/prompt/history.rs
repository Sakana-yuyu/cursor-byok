//! Replay messages as they are stored. The bytes are those Go writes, so that
//! either version reads the other's history and upstream caches still match.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::model::go_json::{self, encode_str};
use crate::model::types::{ContentPart, Message, ToolCall};

/// An object with its members in the order given; `None` leaves one out.
fn object<const N: usize>(members: [Option<(&str, String)>; N]) -> String {
    let members: Vec<_> = members
        .into_iter()
        .flatten()
        .map(|(key, json)| format!("{}:{json}", encode_str(key)))
        .collect();
    format!("{{{}}}", members.join(","))
}

fn array<T>(items: &[T], write: impl Fn(&T) -> String) -> String {
    let items: Vec<_> = items.iter().map(write).collect();
    format!("[{}]", items.join(","))
}

fn filled<'a>(key: &'a str, text: &str) -> Option<(&'a str, String)> {
    (!text.is_empty()).then(|| (key, encode_str(text)))
}

fn part(part: &ContentPart) -> String {
    let image = part.image.as_ref().map(|image| {
        let data =
            (!image.data.is_empty()).then(|| ("data", encode_str(&STANDARD.encode(&image.data))));
        object([
            filled("mime_type", &image.mime_type),
            filled("path", &image.path),
            data,
        ])
    });
    object([
        Some(("type", encode_str(&part.part_type))),
        filled("text", &part.text),
        image.map(|image| ("image", image)),
    ])
}

fn tool_call(call: &ToolCall) -> String {
    let function = object([
        Some(("name", encode_str(&call.function.name))),
        Some(("arguments", encode_str(&call.function.arguments))),
    ]);
    object([
        Some(("id", encode_str(&call.id))),
        (call.index != 0).then(|| ("index", call.index.to_string())),
        Some(("type", encode_str(&call.call_type))),
        Some(("function", function)),
        filled("openai_responses_id", &call.openai_responses_id),
        filled("openai_responses_call_id", &call.openai_responses_call_id),
        filled("openai_responses_status", &call.openai_responses_status),
    ])
}

/// One message as stored JSON.
pub fn encode(message: &Message) -> String {
    let said = |text: &str| !text.trim().is_empty();
    // Left as it is, or with the space around it cut.
    let kept = |key, text: &str| said(text).then(|| (key, encode_str(text)));
    let trimmed = |key, text: &str| said(text).then(|| (key, encode_str(text.trim())));
    let reasoning = said(&message.reasoning_content)
        || (message.role.trim() == "assistant" && !message.tool_calls.is_empty());
    let summary = &message.openai_responses_reasoning_summary;
    // The keys of the message itself go in order, as Go writes a map.
    object([
        Some(("content", encode_str(&message.content))),
        (!message.content_parts.is_empty())
            .then(|| ("content_parts", array(&message.content_parts, part))),
        kept("name", &message.name),
        trimmed(
            "openai_responses_reasoning_id",
            &message.openai_responses_reasoning_id,
        ),
        trimmed(
            "openai_responses_reasoning_status",
            &message.openai_responses_reasoning_status,
        ),
        (!summary.is_null()).then(|| {
            (
                "openai_responses_reasoning_summary",
                go_json::encode_exact(summary),
            )
        }),
        reasoning.then(|| ("reasoning_content", encode_str(&message.reasoning_content))),
        kept("reasoning_signature", &message.reasoning_signature),
        trimmed(
            "reasoning_signature_source",
            &message.reasoning_signature_source,
        ),
        Some(("role", encode_str(&message.role))),
        kept("tool_call_id", &message.tool_call_id),
        (!message.tool_calls.is_empty())
            .then(|| ("tool_calls", array(&message.tool_calls, tool_call))),
    ])
}

/// Reads stored messages back, passing over empty entries and those without a
/// role.
pub fn decode<T: AsRef<[u8]>>(stored: &[T]) -> Result<Vec<Message>, serde_json::Error> {
    let mut messages = Vec::new();
    for raw in stored {
        let raw = raw.as_ref();
        if raw.is_empty() {
            continue;
        }
        let message: Message = serde_json::from_slice(raw)?;
        if !message.role.trim().is_empty() {
            messages.push(message);
        }
    }
    Ok(messages)
}
