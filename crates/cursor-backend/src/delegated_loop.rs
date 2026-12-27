//! The main loop of a delegated worker: one model call after another, each
//! preceded by a settled history, until the model stops calling tools, the
//! worker has used up its steps or passes, or something fails.
//!
//! Everything the loop touches outside itself (the conversation, the model,
//! the tools, the task's checkpoints) is behind [`Worker`], so what is here
//! is only the order of things and what each way out reports.

use crate::delegated_compaction::is_context_overflow;
use crate::delegated_pass::{Identity, PassView, changed_files, overflow_window_ratio};
use crate::delegated_tools::{Invocation, assistant_tool_message, normalize_ids};
use crate::model::types::Message;

/// How many times a model call that overflowed the context is tried again.
pub const COMPACTION_RETRY_LIMIT: usize = 2;

/// The phase a task's checkpoint reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Dispatched,
    Running,
    Completed,
    Failed,
    Canceled,
}

/// Where preparing the worker went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareStage {
    Conversation,
    Compile,
    McpDiscovery,
    ToolFiltering,
}

impl PrepareStage {
    fn progress(self) -> &'static str {
        match self {
            PrepareStage::Conversation => "delegated worker could not initialize",
            PrepareStage::Compile => "delegated worker prompt compilation failed",
            PrepareStage::McpDiscovery => "delegated worker MCP discovery failed",
            PrepareStage::ToolFiltering => "delegated worker tool filtering failed",
        }
    }
}

/// What preparing gives the loop: the conversation compiled for the model,
/// and the tools the worker may be offered.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub messages: Vec<Message>,
    pub tools: Vec<String>,
}

/// What one model call came to.
#[derive(Clone, Debug, Default)]
pub struct PassOutcome {
    pub text: String,
    pub invocations: Vec<Invocation>,
}

/// What the loop hands back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskResult {
    pub output: String,
    pub error: Option<String>,
    pub tool_call_count: usize,
    pub metadata: Vec<(&'static str, String)>,
}

/// The parts of the task request the loop reads.
#[derive(Clone, Debug, Default)]
pub struct LoopRequest {
    pub prompt: String,
    /// 0 for no limit.
    pub max_steps: usize,
    /// The most model calls; 0 or less takes the default.
    pub max_passes: usize,
}

/// What the loop calls out to.
pub trait Worker {
    /// The error text of the task's context once it has ended.
    fn cancelled(&self) -> Option<String>;
    /// One checkpoint of the task, with the text already cut for the report.
    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        recent_tools: &[String],
        changed_files: &[String],
        progress: &str,
        blocker: &str,
    );
    /// The error text made fit for a report to the supervisor.
    fn sanitize(&self, text: &str) -> String;
    /// The name of a call, by which repeated calls are told.
    fn tool_signature(&self, tool_name: &str, args_json: &str) -> String;
    fn prepare(&mut self) -> Result<Prepared, (PrepareStage, String)>;
    fn compact(
        &mut self,
        history: &[Message],
        tools: &[String],
        provider_pass: usize,
        window_ratio: f64,
        previous_sent_input_tokens: i64,
    ) -> Result<PassView, String>;
    fn run_pass(
        &mut self,
        view: &PassView,
        provider_pass: usize,
        overflow_retries: usize,
        window_ratio: f64,
    ) -> (PassOutcome, Option<String>);
    /// The first overflow of a task teaches the channel's window.
    fn learn_context_window(&mut self, sent_tokens: i64);
    fn execute_tool(&mut self, invocation: &Invocation) -> String;
}

pub fn execute(worker: &mut dyn Worker, identity: &Identity, request: &LoopRequest) -> TaskResult {
    if let Some(error) = worker.cancelled() {
        return TaskResult {
            error: Some(error),
            ..TaskResult::default()
        };
    }
    worker.checkpoint(
        Phase::Dispatched,
        1,
        &[],
        &[],
        "delegated worker dispatched",
        "",
    );
    let prepared = match worker.prepare() {
        Ok(prepared) => prepared,
        Err((stage, error)) => {
            let blocker = worker.sanitize(&error);
            worker.checkpoint(Phase::Failed, 1, &[], &[], stage.progress(), &blocker);
            return TaskResult {
                error: Some(error),
                metadata: identity.metadata(0),
                ..TaskResult::default()
            };
        }
    };
    let tools = prepared.tools;
    let mut history = prepared.messages;
    let prompt = request.prompt.trim();
    if !prompt.is_empty() {
        history.push(Message {
            role: "user".to_string(),
            content: prompt.to_string(),
            ..Message::default()
        });
    }
    let max_passes = if request.max_passes == 0 {
        crate::delegated_pass::MAX_PROVIDER_PASSES
    } else {
        request.max_passes
    };
    let mut tool_call_count = 0;
    let mut overflow_retries = 0;
    let mut previous_sent_input_tokens = 0;
    // What the last pass that went through said, handed back as a partial
    // result when the worker runs out of passes or steps.
    let mut last_output_text = String::new();
    let mut provider_pass = 1;
    while provider_pass <= max_passes {
        if let Some(error) = worker.cancelled() {
            worker.checkpoint(
                Phase::Canceled,
                provider_pass,
                &[],
                &[],
                "delegated worker canceled",
                "",
            );
            return TaskResult {
                error: Some(error),
                tool_call_count,
                metadata: identity.metadata(provider_pass),
                ..TaskResult::default()
            };
        }
        worker.checkpoint(
            Phase::Running,
            provider_pass,
            &[],
            &[],
            "delegated worker is running",
            "",
        );
        let window_ratio = overflow_window_ratio(overflow_retries);
        let view = match worker.compact(
            &history,
            &tools,
            provider_pass,
            window_ratio,
            previous_sent_input_tokens,
        ) {
            Ok(view) => view,
            Err(error) => {
                let blocker = worker.sanitize(&error);
                worker.checkpoint(
                    Phase::Failed,
                    provider_pass,
                    &[],
                    &[],
                    "delegated worker context window invalid",
                    &blocker,
                );
                return TaskResult {
                    error: Some(error),
                    tool_call_count,
                    metadata: identity.metadata(provider_pass),
                    ..TaskResult::default()
                };
            }
        };
        let (pass, error) = worker.run_pass(&view, provider_pass, overflow_retries, window_ratio);
        if let Some(error) = error {
            if is_context_overflow(&error) && overflow_retries < COMPACTION_RETRY_LIMIT {
                previous_sent_input_tokens = view.input_tokens;
                overflow_retries += 1;
                if overflow_retries == 1 {
                    worker.learn_context_window(previous_sent_input_tokens);
                }
                // The retry is the same pass over again.
                continue;
            }
            let blocker = worker.sanitize(&error);
            worker.checkpoint(
                Phase::Failed,
                provider_pass,
                &[],
                &[],
                "delegated provider failed",
                &blocker,
            );
            return TaskResult {
                output: pass.text.trim().to_string(),
                error: Some(error),
                tool_call_count,
                metadata: identity.metadata(provider_pass),
            };
        }
        overflow_retries = 0;
        previous_sent_input_tokens = 0;
        let mut invocations = pass.invocations;
        if invocations.is_empty() {
            worker.checkpoint(
                Phase::Completed,
                provider_pass,
                &[],
                &[],
                "delegated worker completed",
                "",
            );
            return TaskResult {
                output: pass.text.trim().to_string(),
                tool_call_count,
                metadata: identity.metadata(provider_pass),
                ..TaskResult::default()
            };
        }
        last_output_text = pass.text.trim().to_string();
        normalize_ids(&mut invocations);
        history.push(assistant_tool_message(&pass.text, &invocations));
        for invocation in &invocations {
            tool_call_count += 1;
            if request.max_steps > 0 && tool_call_count >= request.max_steps {
                worker.checkpoint(
                    Phase::Completed,
                    provider_pass,
                    &[],
                    &[],
                    "delegated worker reached step limit, returning partial results",
                    &format!("step limit: {}", request.max_steps),
                );
                return TaskResult {
                    output: last_output_text,
                    tool_call_count,
                    metadata: identity.metadata(provider_pass),
                    ..TaskResult::default()
                };
            }
            let signature = worker.tool_signature(&invocation.tool_name, &invocation.args_json);
            let changed = changed_files(&invocation.tool_name, &invocation.args_json);
            worker.checkpoint(
                Phase::Running,
                provider_pass,
                &[signature],
                &changed,
                "delegated tool is running",
                "",
            );
            let result = worker.execute_tool(invocation);
            history.push(Message {
                role: "tool".to_string(),
                content: result,
                tool_call_id: invocation.call_id.trim().to_string(),
                name: invocation.tool_name.trim().to_string(),
                ..Message::default()
            });
        }
        provider_pass += 1;
    }
    worker.checkpoint(
        Phase::Completed,
        max_passes,
        &[],
        &[],
        "delegated worker reached pass limit, returning partial results",
        &format!("provider pass limit: {max_passes}"),
    );
    TaskResult {
        output: last_output_text,
        tool_call_count,
        metadata: identity.metadata(max_passes),
        ..TaskResult::default()
    }
}
