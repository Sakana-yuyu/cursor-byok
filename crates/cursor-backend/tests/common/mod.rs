//! Shared by the delegated-worker tests: scenarios built from the compact
//! specs the Go recorders write, and a model that answers from a script.
#![allow(dead_code)]

use cursor_backend::delegated_compaction::{SummaryEvent, SummaryProvider, SummaryRequest};
use cursor_backend::model::types::{ContentPart, ImageContent, Message, ToolCall, ToolFunction};
use serde_json::Value;

pub fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

pub fn build(specs: &Value) -> Vec<Message> {
    specs
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|spec| {
            let mut message = Message {
                role: text(&spec["role"]).to_string(),
                content: format!(
                    "{}{}",
                    text(&spec["content"]),
                    text(&spec["rep"]).repeat(spec["n"].as_u64().unwrap_or(0) as usize)
                ),
                tool_call_id: text(&spec["id"]).to_string(),
                name: text(&spec["name"]).to_string(),
                reasoning_content: text(&spec["reason"]).to_string(),
                reasoning_signature: text(&spec["sig"]).to_string(),
                ..Message::default()
            };
            for id in spec["calls"].as_array().into_iter().flatten() {
                message.tool_calls.push(ToolCall {
                    id: text(id).to_string(),
                    call_type: "function".to_string(),
                    function: ToolFunction {
                        name: "Read".to_string(),
                        arguments: "{\"path\":\"x\"}".to_string(),
                    },
                    ..ToolCall::default()
                });
            }
            if !text(&spec["part_text"]).is_empty() {
                message.content_parts.push(ContentPart {
                    part_type: "text".to_string(),
                    text: text(&spec["part_text"]).to_string(),
                    image: None,
                });
            }
            if spec["image"] == true {
                message.content_parts.push(ContentPart {
                    part_type: "image".to_string(),
                    text: String::new(),
                    image: Some(ImageContent {
                        mime_type: "image/png".to_string(),
                        path: "p.png".to_string(),
                        data: Vec::new(),
                    }),
                });
            }
            message
        })
        .collect()
}

pub fn fnv(text: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:x}")
}

pub fn project(messages: &[Message]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "role": m.role,
                    "hash": fnv(&m.content),
                    "len": m.content.len(),
                    "id": m.tool_call_id,
                    "name": m.name,
                    "calls": m.tool_calls.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// A model that answers from a script, one entry per request.
pub struct Scripted {
    pub script: Vec<Value>,
    pub calls: Vec<Value>,
    pub used: usize,
}

impl SummaryProvider for Scripted {
    fn stream(
        &mut self,
        request: &SummaryRequest,
        sink: &mut dyn FnMut(SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        self.calls.push(serde_json::json!({
            "id": request.model_call_id,
            "n": request.messages.len(),
            "sys": fnv(&request.messages[0].content),
            "user": fnv(&request.messages[1].content),
            "max": request.max_tokens,
            "sysrole": request.messages[0].role,
            "userrole": request.messages[1].role,
        }));
        let step = self
            .script
            .get(self.used)
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"text": "SUMMARY"}));
        self.used += 1;
        if let Some(error) = step["err"].as_str() {
            return Err(error.to_string());
        }
        if step["tool"] == true {
            return sink(SummaryEvent::ToolLikeCompleted);
        }
        if let Some(error) = step["perr"].as_str() {
            let error = (!error.is_empty()).then(|| error.to_string());
            return sink(SummaryEvent::ProviderError(error));
        }
        let chars: Vec<char> = text(&step["text"]).chars().collect();
        let half = chars.len() / 2;
        sink(SummaryEvent::Text(chars[..half].iter().collect()))?;
        sink(SummaryEvent::Text(chars[half..].iter().collect()))
    }
}
