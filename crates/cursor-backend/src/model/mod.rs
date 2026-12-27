//! Request and response transforms shared by the model adapters.
//!
//! Port of the self-contained parts of `internal/backend/agent/model`.

pub mod admission;
pub mod anthropic;
pub mod budget;
pub mod channel;
pub mod compatibility;
pub mod gemini;
pub(crate) mod go_json;
pub mod image;
pub mod messages;
pub mod openai_chat;
pub mod openai_responses;
pub mod router;
pub mod send;
mod special_tokens;
mod think_tags;
pub mod tool_call_id;
pub mod tool_params;
pub mod tool_schema;
pub mod types;
pub mod xml_tool_calls;
pub mod xml_tool_protocol;
