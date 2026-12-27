//! The production local worker executor (Go `localDelegatedAgentAdapter`):
//! the assembly that turns a scheduler task request into a running
//! delegated worker — its identity, its child conversation, the compiled
//! prompt, the model channel, the checkpoints into the scheduler, the
//! progress into the parent stream — and the loop's result back into the
//! scheduler's shape.
//!
//! The worker loop is synchronous and waits for its model calls on the
//! runtime it runs beside, so the executor hands the assembly to a
//! blocking thread of that runtime. What a channel, a parent conversation,
//! a summary model or the MCP runtime are is injected: those belong to the
//! service layer, what is here is the order of the assembly.
//!
//! Gaps of the stream-integration slice this runs under: the task request
//! does not yet carry the open-context conversation ids, the parent tool
//! call, the profile's tool whitelist or its step limit (Go fills them in
//! `buildDelegatedCursorTaskRequest`); they are empty here until the
//! subagent profile registry and the open-context collection are ported.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::delegated_compaction::SummaryProvider;
use crate::delegated_exec::{CursorBridge, McpRuntime};
use crate::delegated_loop::{LoopRequest, Phase, execute};
use crate::delegated_pass::Identity;
use crate::delegated_prepare::{self, Compiler};
use crate::delegated_runner::{PassSink, Runner, UsageRecord};
use crate::delegated_worker::{Checkpoints, LocalWorker, Settings};
use crate::delegation_scheduler::{Cancel, Request, Scheduler, TaskResult};
use crate::executor_registry::Execute;
use crate::history::ConversationFile;
use crate::model::send::{Channel, Client, Timeouts};
use crate::model::types::StreamRequest;
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::BoxFuture;

// The worker borrows its runtimes as trait objects. Handing it a reborrow
// of a box's contents unifies the object lifetime with the worker's other
// borrows, which dropck then reads as the box's destructor possibly using
// them — a borrow cycle no declaration order solves. Implementing the
// traits on the boxes themselves keeps the borrow on the concrete box, and
// the coercion stays an honest unsizing.
impl McpRuntime for Box<dyn McpRuntime> {
    fn resolve_scope(&self, workspace_hint: &str, server: &str) -> String {
        (**self).resolve_scope(workspace_hint, server)
    }

    fn call_tool(
        &mut self,
        scope: &str,
        server: &str,
        tool: &str,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        (**self).call_tool(scope, server, tool, arguments)
    }

    fn list_resources(&mut self, scope: &str, server: &str) -> Result<serde_json::Value, String> {
        (**self).list_resources(scope, server)
    }

    fn read_resource(
        &mut self,
        scope: &str,
        server: &str,
        uri: &str,
    ) -> Result<serde_json::Value, String> {
        (**self).read_resource(scope, server, uri)
    }
}

impl CursorBridge for Box<dyn CursorBridge> {
    fn execute(
        &mut self,
        invocation: &crate::delegated_tools::Invocation,
    ) -> (String, Option<String>) {
        (**self).execute(invocation)
    }
}

impl SummaryProvider for Box<dyn SummaryProvider> {
    fn stream(
        &mut self,
        request: &crate::delegated_compaction::SummaryRequest,
        sink: &mut dyn FnMut(crate::delegated_compaction::SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        (**self).stream(request, sink)
    }
}

/// A progress line for the parent stream (task id, text).
pub type VisibleHook = Arc<dyn Fn(&str, &str) + Send + Sync>;
/// The model channel of one worker, by its request.
pub type ChannelResolver = Arc<dyn Fn(&WorkerRequest) -> Result<ChannelSpec, String> + Send + Sync>;
/// The parent conversation the child forks, by the worker's request.
pub type ParentConversation =
    Arc<dyn Fn(&WorkerRequest) -> Result<Option<ConversationFile>, String> + Send + Sync>;
/// The first overflow of a task teaches the channel's window.
pub type LearnContextWindow = Arc<dyn Fn(&str, i64) + Send + Sync>;

/// What running a model takes, resolved for one worker.
pub struct ChannelSpec {
    pub channel: Channel,
    pub client: Client,
    /// The request with everything but the messages, tools and call id.
    pub template: StreamRequest,
    /// The channel's output setting, or 0.
    pub configured_max_tokens: i64,
    pub configured_from_channel: bool,
    pub context_window: Option<u32>,
}

/// Checkpoints of one task into the scheduler (Go the context-carried
/// publisher of `PublishTaskCheckpoint`).
struct SchedulerCheckpoints {
    scheduler: Scheduler<WorkerRequest>,
    aggregate_id: String,
    task_id: String,
    round: i64,
}

impl Checkpoints for SchedulerCheckpoints {
    fn checkpoint(
        &mut self,
        phase: Phase,
        step: usize,
        recent_tools: &[String],
        changed_files: &[String],
        progress: &str,
        blocker: &str,
    ) {
        let phase = match phase {
            Phase::Dispatched => "dispatched",
            Phase::Running => "running",
            Phase::Completed => "completed",
            Phase::Failed => "failed",
            Phase::Canceled => "canceled",
        };
        self.scheduler.publish_checkpoint(
            &self.task_id,
            crate::loop_detector::Checkpoint {
                aggregate_id: self.aggregate_id.clone(),
                task_id: self.task_id.clone(),
                round: self.round,
                phase: phase.into(),
                step: step as i64,
                recent_tool_names: recent_tools.to_vec(),
                changed_file_summaries: changed_files.to_vec(),
                progress_summary: progress.to_owned(),
                blocker: blocker.to_owned(),
                effective_progress_at: None,
                event_sequence: 0,
            },
        );
    }
}

/// The worker's report to the parent stream: progress lines and the usage
/// of every model call, through the injected hooks. Owning its pieces keeps
/// the worker assembly out of the self-referential lifetime corner.
struct AdapterSink {
    task_id: String,
    visible: VisibleHook,
    usage: Arc<dyn Fn(UsageRecord) + Send + Sync>,
    stopped: Cancel,
    workspace_hint: String,
}

impl PassSink for AdapterSink {
    fn progress(&mut self) {}

    fn text_delta(&mut self, _: &str, _: &str) {}

    fn thinking_delta(&mut self, _: &str, _: &str) {}

    fn visible_update(&mut self, text: &str) {
        (self.visible)(&self.task_id, text);
    }

    fn usage(&mut self, record: UsageRecord) {
        (self.usage)(record);
    }

    fn stopped(&self) -> bool {
        self.stopped.is_cancelled()
    }

    fn sanitize(&self, text: &str) -> String {
        crate::delegation_sanitize::sanitize_text(text, &self.workspace_hint)
    }
}

/// The adapter: what a local worker is assembled from (Go the adapter's
/// injected compiler, provider and hooks). The factories are per task
/// where what they make is borrowed for the run.
pub struct LocalAdapter {
    pub compiler: Arc<dyn Compiler + Send + Sync>,
    /// The model channel of one worker, by its request.
    pub channel_for: ChannelResolver,
    /// The parent conversation the child forks, by the worker's request.
    pub parent_conversation: ParentConversation,
    /// The model the compaction summaries stream from.
    pub summaries: Arc<dyn Fn() -> Box<dyn SummaryProvider> + Send + Sync>,
    /// The MCP runtime, when the deployment has one.
    pub mcp: Option<Arc<dyn Fn() -> Box<dyn McpRuntime> + Send + Sync>>,
    /// The client bridge for the tools that run there, when connected.
    pub bridge: Option<Arc<dyn Fn() -> Box<dyn CursorBridge> + Send + Sync>>,
    /// The first overflow of a task teaches the channel's window
    /// (model id, tokens that did not fit).
    pub learn_context_window: LearnContextWindow,
    /// A progress line for the parent stream (task id, text).
    pub visible: VisibleHook,
    /// Bookkeeping of one model call.
    pub usage: Arc<dyn Fn(UsageRecord) + Send + Sync>,
    /// The scheduler the checkpoints publish into.
    pub scheduler: Scheduler<WorkerRequest>,
    pub timeouts: Timeouts,
    pub first_event_timeout: Duration,
    /// 0 takes the loop's default.
    pub max_passes: usize,
    /// The running count the task identities are numbered with. Start it
    /// at zero and leave it alone.
    pub sequence: AtomicU64,
}

impl LocalAdapter {
    /// The scheduler-facing executor (Go `Execute`). The assembly and the
    /// loop run on a blocking thread: the loop waits for its model calls
    /// on the runtime, which a runtime worker thread may not do.
    pub fn executor(self: Arc<Self>) -> Execute {
        Arc::new(move |cancel: Cancel, request: Request<WorkerRequest>| {
            let adapter = self.clone();
            let handle = tokio::runtime::Handle::current();
            Box::pin(async move {
                match tokio::task::spawn_blocking(move || adapter.run(&cancel, &request, &handle))
                    .await
                {
                    Ok(result) => result,
                    Err(join) => TaskResult {
                        error: Some(format!("local delegated worker thread failed: {join}")),
                        ..Default::default()
                    },
                }
            }) as BoxFuture<'static, TaskResult>
        })
    }

    /// The whole of Go `Execute`: assemble, run the loop, convert. The
    /// preparation's outcome — success or the stage it failed at — is
    /// handed to the worker, so the loop reports it the way Go's inline
    /// preparation did: dispatched first, then the failed checkpoint with
    /// the stage's own words.
    fn run(
        &self,
        cancel: &Cancel,
        request: &Request<WorkerRequest>,
        handle: &tokio::runtime::Handle,
    ) -> TaskResult {
        let data = &request.data;
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let identity = Identity::new(&data.id, sequence);

        let channel = match (self.channel_for)(data) {
            Ok(channel) => channel,
            Err(error) => {
                return convert(
                    &identity,
                    crate::delegated_loop::TaskResult {
                        error: Some(error),
                        metadata: identity.metadata(0),
                        ..Default::default()
                    },
                );
            }
        };

        let prepare_request = delegated_prepare::Request {
            prompt: data.prompt.clone(),
            model_id: data.model_id.clone(),
            model_name: data.model_name.clone(),
            conversation_id: String::new(),
            root_conversation_id: String::new(),
            parent_tool_call: String::new(),
            subagent_type: data.subagent_type.clone(),
            mode: None,
            tool_whitelist: Vec::new(),
        };
        let permissions: std::collections::HashMap<String, bool> = data
            .tool_permission
            .iter()
            .map(|(key, value)| (key.clone(), *value))
            .collect();
        let prepared = delegated_prepare::prepare(
            self.compiler.as_ref(),
            (self.parent_conversation)(data),
            &prepare_request,
            &identity,
            &permissions,
            channel.context_window.unwrap_or(0),
        );
        // The worker needs the conversation whatever preparation came to;
        // a failed preparation leaves it the empty one the loop never uses.
        let (conversation, prepared, stable_message_count) = match prepared {
            Ok((conversation, prepared, stable)) => (conversation, Ok(prepared), stable),
            Err(failure) => (ConversationFile::default(), Err(failure), 0),
        };

        let (aggregate_id, round) = match request.contract.as_ref().or(data.contract.as_ref()) {
            Some(contract) => (contract.aggregate_id.clone(), contract.round),
            None => (String::new(), data.runtime_supervision_round),
        };
        let mut checkpoints = SchedulerCheckpoints {
            scheduler: self.scheduler.clone(),
            aggregate_id,
            task_id: data.id.clone(),
            round,
        };

        // Declaration order is load-bearing here: the pieces the worker
        // borrows are declared first and the trait objects second, so the
        // boxes run their destructors while the borrowed pieces are still
        // alive — dropck reads a trait object's destructor as a possible
        // user of every lifetime the worker's references share.
        let cancel_for_loop = cancel.clone();
        let cancelled = move || {
            if cancel_for_loop.is_cancelled() {
                Some("context canceled".to_owned())
            } else {
                None
            }
        };
        let mut sink = AdapterSink {
            task_id: data.id.clone(),
            visible: self.visible.clone(),
            usage: self.usage.clone(),
            stopped: cancel.clone(),
            workspace_hint: data.workspace_hint.clone(),
        };
        let model_id = data.model_id.clone();
        let learn_context_window = self.learn_context_window.clone();
        let mut learn_window = move |sent: i64| learn_context_window(&model_id, sent);
        let sanitize_workspace = data.workspace_hint.clone();
        let sanitize =
            move |text: &str| crate::delegation_sanitize::sanitize_text(text, &sanitize_workspace);
        let settings = Settings {
            task_id: data.id.clone(),
            model_id: data.model_id.clone(),
            model_name: data.model_name.clone(),
            thinking_effort: data.thinking_effort.clone(),
            workspace_hint: data.workspace_hint.clone(),
            configured_max_tokens: channel.configured_max_tokens,
            configured_from_channel: channel.configured_from_channel,
            context_window: channel.context_window,
            stable_message_count,
        };
        let runner = Runner {
            handle,
            client: &channel.client,
            channel: &channel.channel,
            template: &channel.template,
            task_id: &data.id,
            timeouts: self.timeouts,
            first_event_timeout: self.first_event_timeout,
        };
        let mut summaries = (self.summaries)();
        let mut mcp = self.mcp.as_ref().map(|factory| factory());
        let mut bridge = self.bridge.as_ref().map(|factory| factory());
        let mut worker = LocalWorker {
            settings,
            prepared,
            conversation: &conversation,
            permissions: &permissions,
            runner,
            sink: &mut sink,
            checkpoints: &mut checkpoints,
            summaries: &mut summaries,
            mcp: mcp.as_mut().map(|b| b as &mut dyn McpRuntime),
            bridge: bridge.as_mut().map(|b| b as &mut dyn CursorBridge),
            cancelled: &cancelled,
            sanitize: &sanitize,
            learn_window: &mut learn_window,
        };
        let loop_request = LoopRequest {
            prompt: data.prompt.clone(),
            max_steps: 0,
            max_passes: self.max_passes,
        };
        let result = execute(&mut worker, &identity, &loop_request);
        // End every borrow the worker holds before the pieces it borrowed
        // run their destructors: they were declared before it and are
        // dropped after it.
        drop(worker);
        convert(&identity, result)
    }
}

/// The loop's result in the scheduler's shape.
fn convert(
    identity: &crate::delegated_pass::Identity,
    result: crate::delegated_loop::TaskResult,
) -> TaskResult {
    let metadata = if result.metadata.is_empty() {
        identity.metadata(0)
    } else {
        result.metadata.clone()
    };
    TaskResult {
        output: result.output,
        error: result.error,
        tool_call_count: result.tool_call_count,
        metadata: metadata
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
        ..Default::default()
    }
}
