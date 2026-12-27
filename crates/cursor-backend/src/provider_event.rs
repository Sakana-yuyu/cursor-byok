//! What a text, reasoning or finish event from the provider does to a pass
//! and what the client is told of it (Go `actor.go` `applyProviderModelEvent`,
//! the cases that need nothing but the pass and the broker). Tool calls are
//! handled where tools are.

use std::time::Instant;

use crate::broker::{Broker, BrokerError, Event};
use crate::events;
use crate::pass::{OPENAI_RESPONSES_SOURCE, Pass, ThinkingDone};
use crate::turn::Usage;

/// Go `opaqueThinkingPlaceholder`.
pub fn opaque_thinking_placeholder(signature_source: &str) -> &'static str {
    if signature_source.trim() == OPENAI_RESPONSES_SOURCE {
        "上游未返回本轮推理摘要（OpenAI 原始推理为加密数据，无法在本地解密显示）。"
    } else {
        "上游未返回本轮可读思考内容（思考已被隐藏或加密，无法在本地解密显示）。"
    }
}

/// A tool call the provider finished streaming (Go `runtimecore.ToolInvocation`
/// as the model event carries it; the actor fills in the reasoning it
/// collected and the model call id).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolInvocation {
    pub call_id: String,
    pub tool_name: String,
    /// The arguments as raw JSON.
    pub args_json: String,
    pub provider_item_id: String,
    pub provider_call_id: String,
    pub provider_status: String,
}

/// An event of a provider pass.
#[derive(Clone, Debug)]
pub enum ProviderEvent {
    TextDelta(String),
    ThinkingDelta {
        text: String,
        style: i32,
    },
    ThinkingCompleted {
        done: ThinkingDone,
        style: i32,
    },
    /// A tool call begins to arrive; the client is shown the partial call.
    PartialToolCall {
        call_id: String,
        call: Option<Box<cursor_proto::agent::v1::ToolCall>>,
        args_text_delta: String,
    },
    /// An update to a call the client was told of.
    ToolCallDelta {
        call_id: String,
        delta: Box<cursor_proto::agent::v1::ToolCallDelta>,
    },
    /// The provider finished a tool call. The stream's actor dispatches it:
    /// the visible text is flushed first, then the call is answered, asked
    /// of the client, or run, by what the tool is (Go
    /// `ModelEventKindToolLikeCompleted`).
    ToolInvocation(ToolInvocation),
    /// The pass finished; the usage is what the provider reported.
    TurnFinished {
        finish_reason: String,
        usage: Usage,
    },
    /// The provider failed; `None` when it gave no reason.
    ProviderError(Option<String>),
    /// 本地预检拒绝了请求，尚未调用渠道。
    ContextWindowExceeded,
}

/// Why an event could not be applied.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ApplyError {
    #[error(transparent)]
    Broker(#[from] BrokerError),
    /// The provider's own failure ends the turn (Go `providerTerminalError`);
    /// the text is its cause.
    #[error("{0}")]
    ProviderTerminal(String),
}

fn publish(
    broker: &Broker,
    request_id: &str,
    message: cursor_proto::agent::v1::AgentServerMessage,
) -> Result<(), BrokerError> {
    broker.publish(
        request_id,
        Event {
            message: Some(message),
            ..Event::default()
        },
    )
}

/// Applies the event to the pass and tells the client what it should see.
pub fn apply(
    pass: &mut Pass,
    broker: &Broker,
    request_id: &str,
    event: ProviderEvent,
    now: Instant,
) -> Result<(), ApplyError> {
    match event {
        ProviderEvent::TextDelta(text) => {
            pass.text_delta(&text);
            Ok(publish(broker, request_id, events::text_delta(&text))?)
        }
        ProviderEvent::ThinkingDelta { text, style } => {
            pass.thinking_delta(&text);
            Ok(publish(
                broker,
                request_id,
                events::thinking_delta(&text, style),
            )?)
        }
        ProviderEvent::ThinkingCompleted { done, style } => {
            let source = done.signature_source.clone();
            let outcome = pass.thinking_completed(&done, now);
            if outcome.placeholder {
                publish(
                    broker,
                    request_id,
                    events::thinking_delta(opaque_thinking_placeholder(&source), style),
                )?;
            }
            if outcome.suppressed {
                return Ok(());
            }
            Ok(publish(
                broker,
                request_id,
                events::thinking_completed(outcome.duration_ms),
            )?)
        }
        // The stream's actor dispatches tool calls itself: they flush the
        // pass's text and open bridges, which is more than the pass knows.
        ProviderEvent::PartialToolCall { .. }
        | ProviderEvent::ToolCallDelta { .. }
        | ProviderEvent::ToolInvocation(_) => Ok(()),
        ProviderEvent::TurnFinished {
            finish_reason,
            usage,
        } => {
            pass.finished(&finish_reason, usage);
            Ok(())
        }
        ProviderEvent::ProviderError(cause) => Err(ApplyError::ProviderTerminal(
            cause.unwrap_or_else(|| "provider error".into()),
        )),
        ProviderEvent::ContextWindowExceeded => Err(ApplyError::ProviderTerminal(
            crate::turn_failure::CONTEXT_OVERFLOW_MESSAGE.into(),
        )),
    }
}

/// Go `ModelEventKindPartialToolCall`: a tool call begins to arrive. A call
/// without an id or its description is ignored. The call is remembered as
/// partial; `GenerateImage` is announced as started at once, anything else as
/// a partial call carrying the text of its arguments so far. `display_call`
/// is the call as the client should see it (a task call's display is
/// rewritten by the caller).
pub fn partial_tool_call(
    partial_ids: &mut std::collections::HashSet<String>,
    broker: &Broker,
    request_id: &str,
    model_call_id: &str,
    tool_call_id: &str,
    display_call: Option<cursor_proto::agent::v1::ToolCall>,
    args_text_delta: &str,
) -> Result<(), BrokerError> {
    let tool_call_id = tool_call_id.trim();
    let Some(call) = display_call else {
        return Ok(());
    };
    if tool_call_id.is_empty() {
        return Ok(());
    }
    partial_ids.insert(tool_call_id.to_owned());
    let message = if crate::replay_projection::infer_tool_name(&call) == "GenerateImage" {
        events::tool_call_started(tool_call_id, model_call_id, Some(call))
    } else {
        events::partial_tool_call(tool_call_id, model_call_id, Some(call), args_text_delta)
    };
    publish(broker, request_id, message)
}

/// Go `ModelEventKindToolCallDelta`: an update to a call already arriving.
/// Without an id or the delta nothing is said.
pub fn tool_call_delta(
    broker: &Broker,
    request_id: &str,
    model_call_id: &str,
    tool_call_id: &str,
    delta: Option<cursor_proto::agent::v1::ToolCallDelta>,
) -> Result<(), BrokerError> {
    let Some(delta) = delta else {
        return Ok(());
    };
    if tool_call_id.trim().is_empty() {
        return Ok(());
    }
    publish(
        broker,
        request_id,
        events::tool_call_delta(tool_call_id, model_call_id, delta),
    )
}

/// What a finished tool call carries from the pass it was made in (Go
/// `ModelEventKindToolLikeCompleted`): the reasoning that led to it, and the
/// text said before it, which is to be written to the history first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolContext {
    /// The text to write before the call, when it is not blank.
    pub flush_text: Option<String>,
    pub reasoning: String,
    pub signature: String,
    pub signature_source: String,
    pub item_id: String,
    pub status: String,
    pub summary: Vec<u8>,
}

/// Takes the pass's text for the history and leaves it empty, as Go does once
/// the call is on its way. The reasoning stays with the pass for the next call.
pub fn take_tool_context(pass: &mut Pass) -> ToolContext {
    let text = std::mem::take(&mut pass.text);
    ToolContext {
        flush_text: (!text.trim().is_empty()).then_some(text),
        reasoning: pass.reasoning.clone(),
        signature: pass.signature.clone(),
        signature_source: pass.signature_source.clone(),
        item_id: pass.item_id.clone(),
        status: pass.status.clone(),
        summary: pass.summary.clone(),
    }
}
