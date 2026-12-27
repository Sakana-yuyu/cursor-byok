//! What a delegated worker makes of one model call's stream of events: the
//! text it wrote, the tool calls it made (each carrying the thinking that
//! led to it), and the progress worth showing while it goes on.
//!
//! No network and no store here: the events come in, and what the driver
//! must do about each (tell the supervisor it is alive, show a piece of text
//! on the task's card) comes out.

use crate::delegated_tools::Invocation;
use crate::model::types::{ModelEvent, Usage};
use crate::terminal_file::lossy_per_byte;

/// A shown update is held back until this much text has gathered.
pub const VISIBLE_UPDATE_MIN_BYTES: usize = 320;
/// And is cut to this much.
pub const VISIBLE_UPDATE_MAX_BYTES: usize = 1200;

/// What the driver is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The worker made progress: reset the supervisor's no-progress timer.
    Progress,
    /// Text for the worker's card in the parent stream.
    TextDelta(String),
    /// Thinking for the worker's card in the parent stream.
    ThinkingDelta(String),
    /// A piece of what the worker has said, for the task's progress line.
    VisibleUpdate(String),
}

/// What one model call came to.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub text: String,
    pub invocations: Vec<Invocation>,
    /// What the provider reported at the end of the turn, if it did.
    pub usage: Option<Usage>,
}

/// The text cut and cleaned for a progress line. `sanitize` is the
/// supervisor's cleaning of text.
pub fn visible_progress(text: &str, sanitize: &dyn Fn(&str) -> String) -> String {
    let text = sanitize(text.trim());
    if text.is_empty() {
        return String::new();
    }
    if text.len() > VISIBLE_UPDATE_MAX_BYTES {
        let kept = lossy_per_byte(&text.as_bytes()[..VISIBLE_UPDATE_MAX_BYTES]);
        return format!("{}...", kept.trim());
    }
    text
}

#[derive(Default)]
struct Reasoning {
    text: String,
    signature: String,
    signature_source: String,
    item_id: String,
    status: String,
    summary: serde_json::Value,
}

pub struct Accumulator<'a> {
    sanitize: &'a dyn Fn(&str) -> String,
    text: String,
    visible: String,
    invocations: Vec<Invocation>,
    reasoning: Reasoning,
    usage: Option<Usage>,
}

impl<'a> Accumulator<'a> {
    pub fn new(sanitize: &'a dyn Fn(&str) -> String) -> Self {
        Accumulator {
            sanitize,
            text: String::new(),
            visible: String::new(),
            invocations: Vec::new(),
            reasoning: Reasoning::default(),
            usage: None,
        }
    }

    fn flush_visible(&mut self, force: bool, effects: &mut Vec<Effect>) {
        if self.visible.is_empty() || (!force && self.visible.len() < VISIBLE_UPDATE_MIN_BYTES) {
            return;
        }
        let text = visible_progress(&self.visible, self.sanitize);
        self.visible.clear();
        if !text.is_empty() {
            effects.push(Effect::VisibleUpdate(text));
        }
    }

    /// Take in one event; what it asks of the driver comes back.
    pub fn push(&mut self, event: &ModelEvent) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            ModelEvent::TextDelta(text) => {
                effects.push(Effect::Progress);
                self.text.push_str(text);
                self.visible.push_str(text);
                effects.push(Effect::TextDelta(text.clone()));
                self.flush_visible(false, &mut effects);
            }
            ModelEvent::ThinkingDelta(text) => {
                effects.push(Effect::Progress);
                self.reasoning.text.push_str(text);
                effects.push(Effect::ThinkingDelta(text.clone()));
            }
            ModelEvent::ThinkingCompleted {
                signature, item, ..
            } => {
                // Only a thinking that was signed can be replayed.
                if !signature.trim().is_empty() {
                    self.reasoning.signature = signature.trim().to_string();
                    self.reasoning.signature_source = if item.is_some() {
                        "openai_responses"
                    } else {
                        "anthropic"
                    }
                    .to_string();
                    let (id, status, summary) = match item {
                        Some(item) => (
                            item.id.trim().to_string(),
                            item.status.trim().to_string(),
                            item.summary.clone(),
                        ),
                        None => (String::new(), String::new(), serde_json::Value::Null),
                    };
                    self.reasoning.item_id = id;
                    self.reasoning.status = status;
                    self.reasoning.summary = summary;
                }
            }
            ModelEvent::ToolCall {
                call_id,
                provider_call_id,
                name,
                arguments,
                item_id,
                item_status,
            } => {
                effects.push(Effect::Progress);
                let reasoning = std::mem::take(&mut self.reasoning);
                self.invocations.push(Invocation {
                    call_id: call_id.clone(),
                    tool_name: name.clone(),
                    args_json: arguments.clone(),
                    reasoning_content: reasoning.text,
                    reasoning_signature: reasoning.signature,
                    reasoning_signature_source: reasoning.signature_source,
                    reasoning_provider_item_id: reasoning.item_id,
                    reasoning_provider_status: reasoning.status,
                    reasoning_provider_summary: reasoning.summary,
                    provider_item_id: item_id.clone(),
                    provider_call_id: provider_call_id.clone(),
                    provider_status: item_status.clone(),
                });
            }
            ModelEvent::TurnFinished { usage, .. } => {
                self.flush_visible(true, &mut effects);
                self.reasoning = Reasoning::default();
                self.usage = Some(usage.clone());
            }
        }
        effects
    }

    /// What the call came to, once its stream has ended.
    pub fn finish(self) -> Outcome {
        Outcome {
            text: self.text,
            invocations: self.invocations,
            usage: self.usage,
        }
    }
}
