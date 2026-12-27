//! Tool calls written as text, for models without native tool calling.
//!
//! Scans streamed text for `<tool_call>{"name":…,"arguments":{…}}</tool_call>`
//! blocks. Anything that does not parse is passed through as text, so nothing
//! the model wrote is lost. `<tool_result>` blocks are removed: only the
//! system may write those, and a model inventing one would fake a success.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::go_json;
use super::tool_call_id::namespace_tool_call_id;

const CALL_OPEN: &str = "<tool_call>";
const CALL_CLOSE: &str = "</tool_call>";
const RESULT_OPEN: &str = "<tool_result";
const RESULT_CLOSE: &str = "</tool_result>";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanEvent {
    Text(String),
    Call {
        call_id: String,
        name: String,
        /// A compact JSON object.
        arguments: String,
    },
}

#[derive(Debug, Default, Clone, Copy)]
enum State {
    #[default]
    Text,
    Call,
    Result,
}

#[derive(Debug)]
pub struct XmlToolCallScanner {
    model_call_id: String,
    /// Declared tool names; empty accepts any.
    tools: HashSet<String>,
    state: State,
    pending: String,
    block: String,
    calls: u64,
}

/// How many trailing bytes of `text` could be the start of `tag`.
fn partial_tag_length(text: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&size| text.as_bytes().ends_with(&tag.as_bytes()[..size]))
        .unwrap_or(0)
}

fn push_text(events: &mut Vec<ScanEvent>, text: String) {
    if !text.is_empty() {
        events.push(ScanEvent::Text(text));
    }
}

/// Doubles backslashes that do not start a JSON escape.
fn repair_escapes(input: &str) -> String {
    let mut output = String::with_capacity(input.len() + 8);
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        output.push(c);
        if c != '\\' {
            continue;
        }
        match chars.peek() {
            Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u') => {
                output.extend(chars.next());
            }
            Some(_) => output.push('\\'),
            None => {}
        }
    }
    output
}

/// Go matches JSON keys to fields without regard to case.
fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).or_else(|| {
        object
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

/// Accepts an object, or a string containing one, which weak models often send.
fn compact_arguments(arguments: Option<&Value>) -> Option<String> {
    let value = match arguments {
        None => return Some("{}".into()),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(Value::String(text)) => serde_json::from_str(text.trim()).ok()?,
        Some(_) => return None,
    };
    value.is_object().then(|| go_json::encode(&value))
}

impl XmlToolCallScanner {
    pub fn new(model_call_id: impl Into<String>, tools: impl IntoIterator<Item = String>) -> Self {
        Self {
            model_call_id: model_call_id.into(),
            tools: tools.into_iter().collect(),
            state: State::Text,
            pending: String::new(),
            block: String::new(),
            calls: 0,
        }
    }

    /// Takes the next piece of streamed text, split anywhere.
    pub fn feed(&mut self, delta: &str) -> Vec<ScanEvent> {
        let mut events = Vec::new();
        if delta.is_empty() {
            return events;
        }
        self.pending.push_str(delta);
        loop {
            match self.state {
                State::Call => {
                    // The closing tag may straddle two pieces.
                    self.block.push_str(&std::mem::take(&mut self.pending));
                    let Some(end) = self.block.find(CALL_CLOSE) else {
                        return events;
                    };
                    self.pending = self.block.split_off(end + CALL_CLOSE.len());
                    self.block.truncate(end);
                    self.state = State::Text;
                    let block = std::mem::take(&mut self.block);
                    events.push(self.complete(&block).unwrap_or_else(|| {
                        ScanEvent::Text(format!("{CALL_OPEN}{block}{CALL_CLOSE}"))
                    }));
                }
                State::Result => {
                    let Some(end) = self.pending.find(RESULT_CLOSE) else {
                        // Keep what may be the start of the closing tag.
                        let keep = partial_tag_length(&self.pending, RESULT_CLOSE);
                        self.pending.drain(..self.pending.len() - keep);
                        return events;
                    };
                    self.pending.drain(..end + RESULT_CLOSE.len());
                    self.state = State::Text;
                }
                State::Text => {
                    let call = self.pending.find(CALL_OPEN);
                    let result = self.pending.find(RESULT_OPEN);
                    match (call, result) {
                        (Some(at), other) if other.is_none_or(|other| at < other) => {
                            push_text(&mut events, self.pending[..at].to_string());
                            self.pending.drain(..at + CALL_OPEN.len());
                            self.state = State::Call;
                        }
                        (_, Some(at)) => {
                            push_text(&mut events, self.pending[..at].to_string());
                            self.pending.drain(..at);
                            self.state = State::Result;
                        }
                        _ => {
                            let hold = partial_tag_length(&self.pending, CALL_OPEN)
                                .max(partial_tag_length(&self.pending, RESULT_OPEN));
                            let ready = self.pending.len() - hold;
                            push_text(&mut events, self.pending.drain(..ready).collect());
                            return events;
                        }
                    }
                }
            }
        }
    }

    /// Ends the stream, releasing whatever is still buffered as text.
    pub fn finish(&mut self) -> Vec<ScanEvent> {
        let mut events = Vec::new();
        let pending = std::mem::take(&mut self.pending);
        match std::mem::take(&mut self.state) {
            State::Call => {
                let block = std::mem::take(&mut self.block);
                push_text(&mut events, format!("{CALL_OPEN}{block}{pending}"));
            }
            // An unfinished result block is as fabricated as a finished one.
            State::Result => {}
            State::Text => push_text(&mut events, pending),
        }
        events
    }

    fn complete(&mut self, block: &str) -> Option<ScanEvent> {
        let text = block.trim();
        let payload: Value = serde_json::from_str(text)
            .or_else(|_| serde_json::from_str(&repair_escapes(text)))
            .ok()?;
        let payload = payload.as_object()?;
        let name = field(payload, "name")?.as_str()?.trim();
        if name.is_empty() || (!self.tools.is_empty() && !self.tools.contains(name)) {
            return None;
        }
        let arguments = compact_arguments(field(payload, "arguments"))?;
        self.calls += 1;
        Some(ScanEvent::Call {
            call_id: namespace_tool_call_id(
                &self.model_call_id,
                &format!("xmltool-{}", self.calls),
            ),
            name: name.to_string(),
            arguments,
        })
    }
}
