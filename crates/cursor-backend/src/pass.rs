//! What a turn collects from the provider while a pass runs (the `Provider…`
//! fields of Go's `ActiveStream`).
//!
//! The text and reasoning that arrive in pieces, how often each kind of piece
//! came, what the reasoning was signed with, whether the placeholder for
//! reasoning that cannot be read was shown, and how the pass finished.

use std::time::{Duration, Instant};

use crate::turn::Usage;

/// How many provider passes one turn may make before it is taken for a loop.
pub const PASS_LIMIT: u32 = 200;

/// How long one turn may run.
pub const TURN_DURATION_LIMIT: Duration = Duration::from_secs(3 * 60 * 60);

/// The source whose signature is replay metadata, not something to read.
pub const OPENAI_RESPONSES_SOURCE: &str = "openai_responses";

/// Why a pass may not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PassLimit {
    #[error("达到单回合 provider 调用上限 {PASS_LIMIT}，疑似死循环，已安全停止")]
    Passes,
    #[error("达到单回合时长上限 3h0m0s，已安全停止")]
    Duration,
}

/// The end of a piece of reasoning, as the provider sent it.
#[derive(Clone, Debug, Default)]
pub struct ThinkingDone {
    /// How long it took, if the provider said.
    pub duration_ms: i32,
    pub signature: String,
    pub signature_source: String,
    /// There was reasoning, but none to read.
    pub opaque: bool,
    pub item_id: String,
    pub status: String,
    pub summary: Vec<u8>,
}

/// What the client is to be told about the end of a piece of reasoning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThinkingOutcome {
    /// Show the placeholder for reasoning that cannot be read.
    pub placeholder: bool,
    /// Say nothing: the placeholder was shown before.
    pub suppressed: bool,
    /// The duration to report.
    pub duration_ms: i32,
    /// How many ends of reasoning this pass has had, this one included.
    pub completed: u32,
}

/// The provider's side of a pass, and of the turn it belongs to.
#[derive(Clone, Debug, Default)]
pub struct Pass {
    pub text: String,
    pub text_deltas: u32,
    pub reasoning: String,
    pub signature: String,
    pub signature_source: String,
    pub item_id: String,
    pub status: String,
    pub summary: Vec<u8>,
    pub thinking_deltas: u32,
    pub thinking_completed: u32,
    pub thinking_suppressed: u32,
    /// When the turn first had reasoning that cannot be read, or a pass began.
    pub synthetic_started: Option<Instant>,
    /// The placeholder belongs to the whole turn, not to a pass.
    pub synthetic_published: bool,
    pub finish_reason: String,
    pub usage: Usage,
    /// How many tools the pass asked for.
    pub tool_invocations: u32,
    /// A tool that ends the turn was asked for.
    pub terminal_tool_invocation: bool,
    /// How many passes the stream has made.
    pub pass_count: u32,
    /// The model call the running pass is made with.
    pub model_call_id: String,
    pub turn_started: Option<Instant>,
    /// Tools the provider refused the description of, kept out for the turn.
    pub tool_quarantine: Vec<String>,
    /// The tools the last pass offered.
    pub pass_tool_names: Vec<String>,
}

impl Pass {
    /// A new turn on the stream: all that the last one collected goes.
    pub fn begin_turn(&mut self, now: Instant) {
        self.clear_collected();
        self.thinking_deltas = 0;
        self.text_deltas = 0;
        self.thinking_completed = 0;
        self.thinking_suppressed = 0;
        self.synthetic_started = None;
        self.synthetic_published = false;
        self.tool_quarantine.clear();
        self.pass_tool_names.clear();
        self.turn_started = Some(now);
    }

    /// A pass is about to start. Its number, unless the turn has made too many
    /// or run too long.
    pub fn begin_pass(&mut self, now: Instant) -> Result<u32, PassLimit> {
        if self.pass_count >= PASS_LIMIT {
            return Err(PassLimit::Passes);
        }
        if self
            .turn_started
            .is_some_and(|started| now.saturating_duration_since(started) >= TURN_DURATION_LIMIT)
        {
            return Err(PassLimit::Duration);
        }
        self.pass_count += 1;
        // What this pass has produced alone decides what may be recovered
        // before anything is sent; a continuation does not inherit it.
        self.text_deltas = 0;
        self.thinking_deltas = 0;
        self.thinking_completed = 0;
        self.thinking_suppressed = 0;
        self.clear_collected();
        self.synthetic_started.get_or_insert(now);
        Ok(self.pass_count)
    }

    /// A pass is over: what it collected goes, but not how often.
    pub fn end_pass(&mut self) {
        self.clear_collected();
        self.terminal_tool_invocation = false;
    }

    /// What the pass collected, and how it ended.
    fn clear_collected(&mut self) {
        self.text.clear();
        self.reasoning.clear();
        self.signature.clear();
        self.signature_source.clear();
        self.item_id.clear();
        self.status.clear();
        self.summary.clear();
        self.finish_reason.clear();
        self.usage = Usage::default();
        self.tool_invocations = 0;
    }

    /// A piece of text. How many pieces there have been.
    pub fn text_delta(&mut self, text: &str) -> u32 {
        self.text.push_str(text);
        if !text.is_empty() {
            self.text_deltas += 1;
        }
        self.text_deltas
    }

    /// A piece of reasoning, empty or not. How many pieces there have been, and
    /// how long the reasoning is now.
    pub fn thinking_delta(&mut self, text: &str) -> (u32, usize) {
        self.reasoning.push_str(text);
        self.thinking_deltas += 1;
        (self.thinking_deltas, self.reasoning.len())
    }

    /// The end of a piece of reasoning.
    ///
    /// A signature is kept to replay the reasoning with. Reasoning with a
    /// signature or none to read, when no text of it arrived, is shown as a
    /// placeholder, once for the turn; the ends of it that follow are not
    /// reported.
    pub fn thinking_completed(&mut self, done: &ThinkingDone, now: Instant) -> ThinkingOutcome {
        self.thinking_completed += 1;
        let completed = self.thinking_completed;
        let signature = done.signature.trim();
        let source = done.signature_source.trim();
        if !signature.is_empty() {
            signature.clone_into(&mut self.signature);
            source.clone_into(&mut self.signature_source);
            done.item_id.trim().clone_into(&mut self.item_id);
            done.status.trim().clone_into(&mut self.status);
            self.summary.clone_from(&done.summary);
        }
        let mut outcome = ThinkingOutcome {
            placeholder: false,
            suppressed: false,
            duration_ms: done.duration_ms,
            completed,
        };
        if signature.is_empty() && !done.opaque {
            return outcome;
        }
        if !self.reasoning.trim().is_empty() || !(done.opaque || source == OPENAI_RESPONSES_SOURCE)
        {
            return outcome;
        }
        let started = *self.synthetic_started.get_or_insert(now);
        if outcome.duration_ms <= 0 {
            let elapsed = now.saturating_duration_since(started).as_millis();
            outcome.duration_ms = (elapsed as i32).max(1);
        }
        if self.synthetic_published {
            outcome.suppressed = true;
            self.thinking_suppressed += 1;
        } else {
            self.synthetic_published = true;
            outcome.placeholder = true;
        }
        outcome
    }

    /// The pass has finished, for the reason and with the usage given.
    pub fn finished(&mut self, finish_reason: &str, usage: Usage) {
        finish_reason.trim().clone_into(&mut self.finish_reason);
        self.usage = usage;
    }

    /// A tool was asked for.
    pub fn tool_invoked(&mut self) {
        self.tool_invocations += 1;
    }

    /// Whether the pass has produced anything the client has seen.
    pub fn has_output(&self) -> bool {
        self.text_deltas > 0
            || self.thinking_deltas > 0
            || self.tool_invocations > 0
            || !self.text.is_empty()
            || !self.reasoning.is_empty()
    }
}
