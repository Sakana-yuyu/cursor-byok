//! What a delegated worker settles before each model call: how much room
//! it has, what its history is cut down to, and the small facts it reports
//! along the way.

use crate::delegated_compaction::{
    Stats, SummaryProvider, budget_for_window, compact_with_summary, estimate_messages,
    estimate_text, window,
};
use crate::model::types::Message;
use crate::readonly_shell::{decode_args_map, read_string};

/// Each overflow retry sends this much of what the last one did.
pub const OVERFLOW_RETRY_FACTOR: f64 = 0.8;

/// How many model calls a worker may make before it hands back what it has.
pub const MAX_PROVIDER_PASSES: usize = 50;

/// How much of the window a retry after `retry` overflows may fill.
pub fn overflow_window_ratio(retry: usize) -> f64 {
    let mut ratio = 1.0;
    for _ in 0..retry {
        ratio *= OVERFLOW_RETRY_FACTOR;
    }
    ratio
}

/// Tokens the tool descriptors take (each as its JSON text).
pub fn tool_descriptor_tokens(tools: &[String]) -> i64 {
    tools.iter().map(|tool| estimate_text(tool)).sum()
}

/// Tokens a request of these messages and tools is estimated to take.
pub fn prompt_tokens(messages: &[Message], tools: &[String]) -> i64 {
    estimate_messages(messages) + tool_descriptor_tokens(tools)
}

/// What one model call will carry.
#[derive(Clone, Debug, Default)]
pub struct PassView {
    /// The full history, as the worker keeps it.
    pub history_messages: Vec<Message>,
    /// What is actually sent.
    pub messages: Vec<Message>,
    pub stats: Stats,
    pub budget_tokens: i64,
    pub input_tokens: i64,
    pub previous_sent_input_tokens: i64,
}

fn shrink_error(previous: i64, next: i64) -> String {
    format!(
        "delegated context overflow cannot shrink the remaining structural window (previous={previous} next={next})"
    )
}

/// Cut the history down for the next model call. With room to spare it is
/// sent whole. Otherwise (and not after an overflow, when asking a model for
/// a summary would overflow too) the older part is summarised; failing that,
/// whole old turns are dropped. After an overflow the budget is also held
/// under what the last attempt sent. An error means the history cannot be
/// made smaller, or its tool batches are broken: the caller must stop.
pub fn compact_before_pass(
    provider: &mut dyn SummaryProvider,
    task_id: &str,
    context_window: Option<u32>,
    history: &[Message],
    tools: &[String],
    window_ratio: f64,
    previous_sent_input_tokens: i64,
) -> Result<PassView, String> {
    let mut view = PassView {
        history_messages: history.to_vec(),
        previous_sent_input_tokens,
        ..PassView::default()
    };
    let mut budget = budget_for_window(context_window.map_or(0, i64::from));
    if budget > 0 && window_ratio > 0.0 && window_ratio < 1.0 {
        budget = (budget as f64 * window_ratio) as i64;
    }
    if previous_sent_input_tokens > 0 {
        let mut retry_input = (previous_sent_input_tokens as f64 * OVERFLOW_RETRY_FACTOR) as i64;
        if retry_input >= previous_sent_input_tokens {
            retry_input = previous_sent_input_tokens - 1;
        }
        let retry_messages = (retry_input - tool_descriptor_tokens(tools)).max(1);
        if budget <= 0 || retry_messages < budget {
            budget = retry_messages;
        }
    }
    if budget <= 0 {
        view.messages = history.to_vec();
        view.input_tokens = prompt_tokens(&view.messages, tools);
        return Ok(view);
    }
    let mut stats = Stats::default();
    if previous_sent_input_tokens == 0 {
        let (out, changed) = compact_with_summary(
            provider,
            task_id,
            context_window,
            history.to_vec(),
            budget,
            0,
        );
        if changed || estimate_messages(&out) <= budget {
            stats.before_tokens = estimate_messages(history);
            stats.after_tokens = estimate_messages(&out);
            view.input_tokens = prompt_tokens(&out, tools);
            view.messages = out;
            view.stats = stats;
            view.budget_tokens = budget;
            return Ok(view);
        }
    }
    let (out, _) = window(history, budget, Some(&mut stats))
        .map_err(|error| format!("build delegated context window: {error}"))?;
    view.input_tokens = prompt_tokens(&out, tools);
    view.messages = out;
    view.stats = stats;
    view.budget_tokens = budget;
    if previous_sent_input_tokens > 0 && view.input_tokens >= previous_sent_input_tokens {
        return Err(shrink_error(previous_sent_input_tokens, view.input_tokens));
    }
    Ok(view)
}

/// The file a call that writes will touch, for the task's progress report.
pub fn changed_files(tool_name: &str, args_json: &str) -> Vec<String> {
    let tool = tool_name.trim();
    if !matches!(
        tool,
        "Write"
            | "PatchEdit"
            | "PatchEditLines"
            | "PatchEditSpan"
            | "Edit"
            | "Delete"
            | "GenerateImage"
    ) {
        return Vec::new();
    }
    let Ok(args) = decode_args_map(args_json) else {
        return Vec::new();
    };
    let path = if tool == "GenerateImage" {
        read_string(&args, &["file_path", "filePath", "path", "Path"])
    } else {
        read_string(
            &args,
            &["path", "file_path", "filePath", "Path", "FilePath"],
        )
    };
    let path = path.trim();
    if path.is_empty() {
        Vec::new()
    } else {
        vec![path.to_string()]
    }
}

/// The ids a worker's task goes by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub task_id: String,
    pub request_id: String,
    pub conversation_id: String,
    pub run_id: String,
}

impl Identity {
    /// `sequence` is the adapter's running count of tasks.
    pub fn new(task_id: &str, sequence: u64) -> Identity {
        let task_id = match task_id.trim() {
            "" => format!("local-delegated-{sequence}"),
            id => id.to_string(),
        };
        let prefix = format!("{task_id}-local-{sequence}");
        Identity {
            request_id: format!("{prefix}-request"),
            conversation_id: format!("{prefix}-conversation"),
            run_id: format!("{prefix}-run"),
            task_id,
        }
    }

    /// What a result carries about the task; `provider_pass` is left out at 0.
    pub fn metadata(&self, provider_pass: usize) -> Vec<(&'static str, String)> {
        let mut metadata = vec![
            ("task_id", self.task_id.clone()),
            ("request_id", self.request_id.clone()),
            ("conversation_id", self.conversation_id.clone()),
            ("run_id", self.run_id.clone()),
        ];
        if provider_pass > 0 {
            metadata.push(("provider_pass", provider_pass.to_string()));
        }
        metadata
    }
}

/// How many leading messages of the sent window still match what the
/// compiler marked stable (system messages are not counted on either side).
pub fn stable_message_count(
    compiled_stable: usize,
    compiled_messages: &[Message],
    messages: &[Message],
) -> usize {
    if compiled_stable == 0 || compiled_messages.is_empty() || messages.is_empty() {
        return 0;
    }
    let is_system = |m: &&Message| m.role.trim() == "system";
    let stable: Vec<&Message> = compiled_messages
        .iter()
        .filter(|m| !is_system(m))
        .take(compiled_stable)
        .collect();
    messages
        .iter()
        .filter(|m| !is_system(m))
        .zip(&stable)
        .take_while(|(sent, stable)| sent == *stable)
        .count()
}

/// How long a worker's model call may go without any event before it is
/// given up on.
pub const FIRST_EVENT_TIMEOUT_SECS: u64 = 90;

/// The id of one model call of a task.
pub fn model_call_id(task_id: &str, provider_pass: usize) -> String {
    format!("{task_id}-model-{provider_pass}")
}

/// What a provider request records about the pass, besides the budget's own
/// notes (`knobs` is where those were put).
pub fn pass_knobs(
    knobs: &mut serde_json::Map<String, serde_json::Value>,
    task_id: &str,
    provider_pass: usize,
    window_ratio: f64,
) {
    knobs.insert("delegated_task_id".into(), task_id.into());
    knobs.insert("delegated_provider_pass".into(), provider_pass.into());
    knobs.insert("delegated_context_window_ratio".into(), window_ratio.into());
}

/// The compile summary of the request: the compiler's, then the pass.
pub fn compile_summary(compiled: &str, provider_pass: usize) -> String {
    format!("{compiled} delegated_pass={provider_pass}")
}

/// How the model call is recorded once it ends.
pub fn usage_status(failed: bool) -> &'static str {
    if failed {
        "provider_error"
    } else {
        "completed"
    }
}

/// The error of a call that gave no event in time, if that is what ended it:
/// no event came, the call's own wait ran out, and the task was not stopped.
pub fn first_event_error(
    error: &str,
    got_event: bool,
    wait_ran_out: bool,
    task_stopped: bool,
) -> String {
    if !got_event && wait_ran_out && !task_stopped {
        return format!("delegated provider produced no event within 1m30s: {error}");
    }
    error.to_owned()
}
