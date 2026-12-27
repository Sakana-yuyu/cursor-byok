//! Asking the model for a compaction summary: what it is asked, how much it
//! may write, and how its answer is gathered (Go `buildCompactionSummaryMessages`
//! and `generateCompactionSummary` in `compaction.go`).

use crate::compaction::estimate_prompt_tokens;
use crate::compaction_entries::Plan;
use crate::model::types::Message;

/// How long a summary may be at most, in tokens.
pub const SUMMARY_OUTPUT_MAX_TOKENS: i64 = 4096;
/// Tokens kept free of a request on top of its output.
pub const PROVIDER_OUTPUT_SAFETY_TOKENS: i64 = 1024;
/// The window assumed when a conversation has none recorded.
pub const PROJECTED_CONVERSATION_MAX_TOKENS: i64 = 64000;
/// The code of a request that cannot fit even after compaction.
pub const OVERFLOW_TERMINAL_CODE: &str = "context_overflow_after_compaction";
/// The trigger of the quiet maintenance that is not shown to the client.
pub const PROJECTION_TRIGGER: &str = "auto_projection";

/// A failure that ends the turn, with the code the client is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = self.message.trim();
        if !message.is_empty() {
            return f.write_str(message);
        }
        match self.code.trim() {
            "" => f.write_str("compaction failed"),
            code => f.write_str(code),
        }
    }
}

/// The system prompt and the history to compact, as the model is shown them.
pub fn summary_messages(plan: &Plan) -> Result<Vec<Message>, String> {
    let system = cursor_core::prompt::read_compaction_prompt()?;
    let system = system.trim();
    if system.is_empty() {
        return Err("compaction prompt asset is empty".into());
    }
    let mut sections: Vec<String> = Vec::new();
    if !plan.existing_summary.trim().is_empty() {
        sections.push(format!(
            "Existing summary:\n{}",
            plan.existing_summary.trim()
        ));
    }
    let mut lines = Vec::new();
    for (index, turn) in plan.compacted_turns.iter().enumerate() {
        let mut parts: Vec<&str> = Vec::new();
        let user = format!("user={}", turn.user_text.trim());
        if !turn.user_text.trim().is_empty() {
            parts.push(&user);
        }
        parts.extend(turn.steps.iter().map(String::as_str));
        if parts.is_empty() {
            continue;
        }
        lines.push(format!("{}. {}", index + 1, parts.join(" | ")));
    }
    if !lines.is_empty() {
        sections.push(format!("History to compact:\n{}", lines.join("\n")));
    }
    if !plan.hook_message.trim().is_empty() {
        sections.push(format!(
            "Pre-compact hook guidance:\n{}",
            plan.hook_message.trim()
        ));
    }
    if !plan.manual_instruction.trim().is_empty() {
        sections.push(format!(
            "User emphasis for this manual compact:\n{}",
            plan.manual_instruction.trim()
        ));
    }
    sections.push("Return only the replacement summary text.".into());
    let message = |role: &str, content: String| Message {
        role: role.into(),
        content,
        ..Message::default()
    };
    Ok(vec![
        message("system", system.to_owned()),
        message("user", sections.join("\n\n")),
    ])
}

/// How many tokens the summary may take, or the failure when even that does
/// not fit the window.
pub fn summary_max_tokens(plan: &Plan, messages: &[Message]) -> Result<i64, TerminalError> {
    let mut max_tokens = SUMMARY_OUTPUT_MAX_TOKENS;
    if plan.context_window_size > 0 {
        let estimated = estimate_prompt_tokens(messages, &[]);
        let remaining = plan.context_window_size - estimated - PROVIDER_OUTPUT_SAFETY_TOKENS;
        if remaining < max_tokens {
            max_tokens = remaining.max(1);
        }
        let window = plan.context_window_size.min(i64::from(u32::MAX));
        validate_budget(window, estimated, max_tokens)?;
    }
    Ok(max_tokens)
}

fn validate_budget(window: i64, estimated: i64, max_tokens: i64) -> Result<(), TerminalError> {
    let window = if window > 0 {
        window
    } else {
        PROJECTED_CONVERSATION_MAX_TOKENS
    };
    if estimated <= 0 {
        return Ok(());
    }
    let max_tokens = max_tokens.max(1);
    if estimated + max_tokens + PROVIDER_OUTPUT_SAFETY_TOKENS <= window {
        return Ok(());
    }
    Err(TerminalError {
        code: OVERFLOW_TERMINAL_CODE.into(),
        message: format!(
            "provider request exceeds context window after compaction (input={estimated} output={max_tokens} safety={PROVIDER_OUTPUT_SAFETY_TOKENS} window={window})"
        ),
    })
}

/// What the summarizing model reports of its turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub provider: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub usage_present: bool,
    pub cache_read_present: bool,
    pub cache_write_present: bool,
}

/// One thing the summarizing model does.
#[derive(Clone, Debug)]
pub enum Event {
    TextDelta(String),
    ThinkingDelta,
    ThinkingCompleted,
    ToolLikeCompleted,
    TurnFinished(Usage),
    ProviderError(Option<String>),
    Other,
}

/// What to do about an event.
#[derive(Debug, PartialEq, Eq)]
pub enum Reaction {
    Nothing,
    /// Show the summary written so far to the client.
    Show(String),
    /// The summary cannot go on; the message says why.
    Fail(String),
    /// The provider failed: the turn ends with this cause.
    ProviderFailed(String),
}

/// Gathers a summary as the model streams it.
#[derive(Debug)]
pub struct Collector {
    quiet: bool,
    pub accumulated: String,
    pub usage: Usage,
}

impl Collector {
    /// `trigger` is the plan's trigger: quiet maintenance shows nothing.
    pub fn new(trigger: &str) -> Self {
        Collector {
            quiet: trigger == PROJECTION_TRIGGER,
            accumulated: String::new(),
            usage: Usage::default(),
        }
    }

    pub fn handle(&mut self, event: Event) -> Reaction {
        match event {
            Event::TextDelta(text) => {
                self.accumulated.push_str(&text);
                if self.quiet || self.accumulated.trim().is_empty() {
                    return Reaction::Nothing;
                }
                Reaction::Show(self.accumulated.clone())
            }
            Event::ToolLikeCompleted => {
                Reaction::Fail("compaction summary generation must not invoke tools".into())
            }
            Event::TurnFinished(usage) => {
                self.usage = usage;
                Reaction::Nothing
            }
            Event::ProviderError(cause) => {
                Reaction::ProviderFailed(cause.unwrap_or_else(|| "provider error".into()))
            }
            Event::ThinkingDelta | Event::ThinkingCompleted | Event::Other => Reaction::Nothing,
        }
    }

    /// The finished summary.
    pub fn summary(&self) -> String {
        self.accumulated.trim().to_owned()
    }
}
