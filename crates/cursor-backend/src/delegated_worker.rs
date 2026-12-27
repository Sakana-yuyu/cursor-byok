//! The delegated worker the loop drives, put together from its parts: the
//! prepared conversation and tools, the settling of the history before each
//! pass, the model call through the gateway, the tools it may run and the
//! reports it makes along the way (Go `localDelegatedAgentAdapter`).

use std::collections::HashMap;

use crate::delegated_compaction::SummaryProvider;
use crate::delegated_exec::{CursorBridge, Env, McpRuntime, execute_tool};
use crate::delegated_loop::{PassOutcome, Phase, PrepareStage, Prepared, Worker};
use crate::delegated_pass::{PassView, compact_before_pass, stable_message_count};
use crate::delegated_runner::{PassSink, Runner};
use crate::delegated_tools::Invocation;
use crate::history::ConversationFile;
use crate::model::types::Message;
use crate::output_budget::{self, Input as BudgetInput};
use crate::tool_signature::signature;

/// What a task reports at each checkpoint.
pub trait Checkpoints {
    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        recent_tools: &[String],
        changed_files: &[String],
        progress: &str,
        blocker: &str,
    );
}

/// What the task asks of the model and the budget, from its request.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub task_id: String,
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    pub workspace_hint: String,
    /// The channel's output setting, or 0.
    pub configured_max_tokens: i64,
    pub configured_from_channel: bool,
    pub context_window: Option<u32>,
    /// How many of the compiled messages the compiler marked stable.
    pub stable_message_count: usize,
}

/// Everything a worker is made of.
pub struct LocalWorker<'a> {
    pub settings: Settings,
    pub prepared: Result<Prepared, (PrepareStage, String)>,
    pub conversation: &'a ConversationFile,
    pub permissions: &'a HashMap<String, bool>,
    pub runner: Runner<'a>,
    pub sink: &'a mut dyn PassSink,
    pub checkpoints: &'a mut dyn Checkpoints,
    pub summaries: &'a mut dyn SummaryProvider,
    pub mcp: Option<&'a mut dyn McpRuntime>,
    pub bridge: Option<&'a mut dyn CursorBridge>,
    pub cancelled: &'a dyn Fn() -> Option<String>,
    pub sanitize: &'a dyn Fn(&str) -> String,
    /// Told the first time a task overflows, with what it sent.
    pub learn_window: &'a mut dyn FnMut(i64),
}

impl Worker for LocalWorker<'_> {
    fn cancelled(&self) -> Option<String> {
        (self.cancelled)()
    }

    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        recent_tools: &[String],
        changed_files: &[String],
        progress: &str,
        blocker: &str,
    ) {
        self.checkpoints
            .checkpoint(phase, step, recent_tools, changed_files, progress, blocker);
    }

    fn sanitize(&self, text: &str) -> String {
        (self.sanitize)(text)
    }

    fn tool_signature(&self, tool_name: &str, args_json: &str) -> String {
        signature(tool_name, args_json)
    }

    fn prepare(&mut self) -> Result<Prepared, (PrepareStage, String)> {
        self.prepared.clone()
    }

    fn compact(
        &mut self,
        history: &[Message],
        tools: &[String],
        _provider_pass: usize,
        window_ratio: f64,
        previous_sent_input_tokens: i64,
    ) -> Result<PassView, String> {
        compact_before_pass(
            self.summaries,
            &self.settings.task_id,
            self.settings.context_window,
            history,
            tools,
            window_ratio,
            previous_sent_input_tokens,
        )
    }

    fn run_pass(
        &mut self,
        view: &PassView,
        provider_pass: usize,
        _overflow_retries: usize,
        _window_ratio: f64,
    ) -> (PassOutcome, Option<String>) {
        let (compiled, tools) = match &self.prepared {
            Ok(prepared) => (prepared.messages.clone(), prepared.tools.clone()),
            Err(_) => (Vec::new(), Vec::new()),
        };
        let window = crate::compaction::window_size(self.conversation.token_details_max_tokens);
        let estimated = crate::compaction::estimate_prompt_tokens_anchored(
            Some(crate::compaction::UsageAnchor {
                tokens: self.conversation.usage_anchor_tokens,
                message_count: self.conversation.usage_anchor_message_count,
            }),
            &view.messages,
            &tools,
        );
        let budget = output_budget::resolve(&BudgetInput {
            model_id: &self.settings.model_id,
            model_name: &self.settings.model_name,
            configured_max_tokens: self.settings.configured_max_tokens,
            configured_from_channel: self.settings.configured_from_channel,
            context_window: window,
            estimated_prompt_tokens: estimated,
            thinking_effort: &self.settings.thinking_effort,
            recovery_floor: 0,
        });
        if let Err(error) = output_budget::validate_request(window, estimated, budget.max_tokens) {
            return (PassOutcome::default(), Some(error));
        }
        let stable = stable_message_count(
            self.settings.stable_message_count,
            &compiled,
            &view.messages,
        );
        let request = self.runner.request(
            view,
            &tools,
            provider_pass,
            budget.max_tokens,
            stable as i64,
        );
        self.runner.run_pass(self.sink, &request)
    }

    fn learn_context_window(&mut self, sent_tokens: i64) {
        (self.learn_window)(sent_tokens);
    }

    fn execute_tool(&mut self, invocation: &Invocation) -> String {
        let mut env = Env {
            workspace_hint: &self.settings.workspace_hint,
            mcp: self
                .mcp
                .as_mut()
                .map(|mcp| &mut **mcp as &mut dyn McpRuntime),
            bridge: self
                .bridge
                .as_mut()
                .map(|bridge| &mut **bridge as &mut dyn CursorBridge),
            cancelled: self.cancelled,
        };
        execute_tool(&mut env, self.permissions, self.conversation, invocation)
    }
}
