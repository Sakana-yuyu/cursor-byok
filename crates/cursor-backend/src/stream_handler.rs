//! The actor of one stream: it takes commands one at a time and does them
//! with the pieces that are ported (Go `handleStreamCommand`, for the run
//! and cancel commands). What a command asks of others is kept in the
//! handler's lists for whoever drives the stream to take away.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;

use crate::actor::Handler;
use crate::broker::Broker;
use crate::broker::Phase;
use crate::control::{ProviderAction, Snapshot, Step};
use crate::done::{DoneAttempt, DoneFacts, done_plan};
use crate::done_driver::{Handled, carry_out};
use crate::done_effects::{DoneOutbound, PassEnd};
use crate::entries::assistant_text_entry;
use crate::history::ConversationFileStore;
use crate::provider_event::{ApplyError, ProviderEvent, apply};
use crate::replay_projection::has_replayable_reasoning;
use crate::runtime::Runtime;
use crate::service_cancel::{CancelIntent, PendingExec, handle_cancel};
use crate::service_cancel_effects::{Outbound, StreamCancel, deliver};
use crate::service_run::handle_run;
use crate::service_run_effects::{RunRequest, StreamRun, TurnPlan};
use crate::turn::{Disposition, PendingCompletion, Usage};

/// What a stream's actor is told.
pub enum StreamCommand {
    Run(Box<TurnPlan>),
    Cancel(CancelIntent),
    /// The driver has prepared a provider request and asks the actor to open
    /// its pass. The actor owns the pass count, token and runtime state.
    BeginProviderPass(Box<BeginProviderPass>),
    /// An event of the provider pass whose token is given; one from an older
    /// pass (or with no token) is not meant for the stream and is dropped.
    Provider {
        token: u64,
        event: ProviderEvent,
    },
    /// The provider pass ended well. `awaiting_user`: one of the questions
    /// waiting for the client is for the user to answer.
    ProviderDone {
        token: u64,
        model_call_id: String,
        awaiting_user: bool,
    },
    /// The client answered an instruction it was sent (Go
    /// `handleExecResult`).
    ExecResult(Box<cursor_proto::agent::v1::ExecClientMessage>),
    /// The client reported on an instruction's transport (Go
    /// `handleExecControl`).
    ExecControl(Box<cursor_proto::agent::v1::ExecClientControlMessage>),
    /// A metadata message that does not drive the provider (Go
    /// `handleMetadataIntent`).
    Metadata(Box<MetadataInput>),
    /// The client answered a question it was asked (Go
    /// `handleInteractionResult`).
    InteractionResult(Box<cursor_proto::agent::v1::InteractionResponse>),
    /// A timer the stream scheduled fired (Go `handleTimerEvent`).
    TimerFired {
        /// What the timer was for, as Go's `streamTimerKind` names it.
        kind: String,
        /// The exec or interaction it was about.
        exec_id: String,
        message_id: u32,
        reason: String,
    },
    /// A compaction the stream asked for ended, well or not (Go
    /// `streamCommandCompactionEvent`).
    Compaction(Box<CompactionEvent>),
    /// A delegated batch the stream is waiting for ended (Go
    /// `streamCommandDelegationResult`).
    DelegationResult(Box<DelegationResult>),
}

/// What the end of a delegated batch carries (Go `streamDelegationResult`).
#[derive(Clone, Debug)]
pub struct DelegationResult {
    pub exec_id: String,
    pub aggregate_id: String,
    pub tool_call_id: String,
    pub payload: String,
}

/// What the end of a compaction carries (Go `streamCompactionEvent`). The
/// token tells it apart from a compaction that was superseded on the way.
#[derive(Clone, Debug)]
pub struct CompactionEvent {
    pub token: u64,
    pub plan: Option<crate::compaction_entries::Plan>,
    pub summary_text: String,
    pub error: Option<String>,
}

/// What a metadata message from the client carries (the metadata half of
/// Go `InboundIntent`).
#[derive(Clone, Debug, Default)]
pub struct MetadataInput {
    pub kind: String,
    pub starts_run: bool,
    pub has_explicit_mode: bool,
    pub mode: cursor_proto::agent::v1::AgentMode,
    /// Where the mode change came from, as recorded.
    pub mode_source: String,
    /// The message it arrived with, for the actions it may report.
    pub client_message: Option<Box<cursor_proto::agent::v1::AgentClientMessage>>,
}

/// What the driver knows of the provider request before its pass is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeginProviderPass {
    pub model_call_id: String,
    pub request_max_tokens: i64,
    pub estimated_prompt_tokens: i64,
}

/// A provider pass the actor opened; the driver may start its request now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPass {
    pub token: u64,
    pub model_call_id: String,
    pub pass_count: u32,
}

/// 区分尚未发送的本地拦截和渠道已经收到的请求。
#[derive(Debug)]
pub enum ProviderFailure {
    ContextWindowExceeded,
    Upstream(PendingCompletion),
}

/// What the stream's actor asked others to do, taken by the driver.
#[derive(Debug, Default)]
pub struct Requests {
    pub run: Vec<RunRequest>,
    /// The ends of passes the driver carries out: what to try, in order, and
    /// the completion they are for.
    pub done: Vec<DoneRequest>,
    /// Provider passes opened for the driver to start.
    pub provider: Vec<ProviderPass>,
    pub outbound: Vec<Outbound>,
    /// The turn is to go on: the driver prepares and starts another pass
    /// (Go `reconcileStream` driving the provider outside a pass's end).
    pub drive_provider: bool,
    /// Turns whose completion everything waited for is answered: the driver
    /// completes them as Go `completeSuccessfulTurn` does.
    pub complete: Vec<PendingCompletion>,
    /// 渠道异常需独立结算，避免后续的完成消息覆盖错误。
    pub provider_failure: Option<ProviderFailure>,
}

/// The end of a pass, as far as the actor took it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneRequest {
    pub plan: Vec<DoneAttempt>,
    pub completion: PendingCompletion,
    /// Why the provider said this pass stopped.
    pub finish_reason: String,
    /// How the plan was carried out as far as the history goes; an error is
    /// for the driver to fail the stream with.
    pub handled: Result<Handled, String>,
    /// What is left for the driver, in order.
    pub outbound: Vec<DoneOutbound>,
    /// The stream is to fail with this code and cause.
    pub failure: Option<(String, String)>,
}

/// The state one stream's actor owns.
pub struct StreamHandler {
    pub request_id: String,
    pub store: Arc<ConversationFileStore>,
    pub broker: Broker,
    pub runtime: Runtime<PendingExec, crate::bridge::interaction::PendingInteraction>,
    /// Whether the conversation's checkpoint was set up: taken to be so once
    /// a run has asked for the checkpoint to be replaced, as in Go.
    pub checkpoint_initialized: bool,
    pub requests: Arc<Mutex<Requests>>,
    /// Compiles the compacted candidate so its cost can be validated before
    /// it replaces the history (Go `applyCompactionPlan`). The same compiler
    /// the driver prepares passes with.
    pub compiler: crate::prompt_compile::DefaultCompiler,
    /// The shared multitask delegation coordinator and the mirror its
    /// deliveries come back through; `None` for a stream that cannot
    /// delegate (Go's service always has one once multitask is configured).
    pub delegation: Option<crate::delegation_dispatch::DelegationHarness>,
}

impl Handler<StreamCommand, String> for StreamHandler {
    fn handle(&mut self, command: StreamCommand) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            match command {
                StreamCommand::Run(plan) => {
                    let mut effects = StreamRun {
                        store: &self.store,
                        broker: &self.broker,
                        runtime: &mut self.runtime,
                        plan: *plan,
                        requests: Vec::new(),
                        saved: None,
                    };
                    let result = handle_run(&mut effects);
                    let requests = std::mem::take(&mut effects.requests);
                    // A new turn drops every pending exec; the aggregates
                    // behind delegation execs are no longer current and wind
                    // down at their next decision point.
                    if let Some(delegation) = &self.delegation {
                        delegation.mirror.clear();
                    }
                    self.checkpoint_initialized |=
                        requests.contains(&RunRequest::ReplaceCheckpoint);
                    self.requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .run
                        .extend(requests);
                    result.map(|_| ())
                }
                StreamCommand::BeginProviderPass(begin) => {
                    let Some((status, provider_active)) = self
                        .broker
                        .with(&self.request_id, |s| (s.status, s.provider_active))
                    else {
                        return Ok(());
                    };
                    if status.is_terminal() || provider_active {
                        return Ok(());
                    }
                    let pass_count = self
                        .runtime
                        .pass
                        .begin_pass(std::time::Instant::now())
                        .map_err(|error| error.to_string())?;
                    self.runtime.pass.model_call_id = begin.model_call_id.clone();
                    self.runtime.recovery.request_max_tokens = begin.request_max_tokens;
                    self.runtime.recovery.estimated_prompt_tokens = begin.estimated_prompt_tokens;
                    self.runtime.control.pass_started();
                    let token = self
                        .broker
                        .with(&self.request_id, |s| {
                            s.provider_token = s.provider_token.wrapping_add(1);
                            if s.provider_token == 0 {
                                s.provider_token = 1;
                            }
                            s.provider_active = true;
                            s.status = crate::broker::Status::Streaming;
                            s.phase = Phase::ProviderRunning;
                            s.provider_token
                        })
                        .unwrap_or(0);
                    if token != 0 {
                        self.requests
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .provider
                            .push(ProviderPass {
                                token,
                                model_call_id: begin.model_call_id.clone(),
                                pass_count,
                            });
                    }
                    Ok(())
                }
                StreamCommand::Provider { token, event } => {
                    let current = self
                        .broker
                        .with(&self.request_id, |s| s.provider_token)
                        .unwrap_or(0);
                    if token == 0 || current != token {
                        return Ok(());
                    }
                    match event {
                        // 渠道返回的错误正文可能包含认证信息，客户端只接收可操作的错误说明。
                        ProviderEvent::ProviderError(_) | ProviderEvent::ContextWindowExceeded => {
                            self.broker.with(&self.request_id, |stream| {
                                stream.provider_active = false;
                                stream.phase = Phase::Failed;
                            });
                            let failure = if matches!(event, ProviderEvent::ContextWindowExceeded) {
                                ProviderFailure::ContextWindowExceeded
                            } else {
                                let (conversation_id, turn_seq) = self.identity();
                                ProviderFailure::Upstream(PendingCompletion {
                                    conversation_id,
                                    request_id: self.request_id.clone(),
                                    turn_seq,
                                    model_call_id: self.runtime.pass.model_call_id.clone(),
                                    usage: self.runtime.pass.usage.clone(),
                                    ..Default::default()
                                })
                            };
                            self.requests
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .provider_failure = Some(failure);
                            Ok(())
                        }
                        ProviderEvent::PartialToolCall {
                            call_id,
                            call,
                            args_text_delta,
                        } => {
                            if call_id.trim().is_empty() || call.is_none() {
                                return Ok(());
                            }
                            self.runtime.partial_tool_call_ids.insert(call_id.clone());
                            let model_call_id = self.runtime.pass.model_call_id.clone();
                            let message = if crate::replay_projection::infer_tool_name(
                                call.as_deref().unwrap(),
                            ) == "GenerateImage"
                            {
                                crate::events::tool_call_started(
                                    &call_id,
                                    &model_call_id,
                                    call.map(|c| *c),
                                )
                            } else {
                                crate::events::partial_tool_call(
                                    &call_id,
                                    &model_call_id,
                                    call.map(|c| *c),
                                    &args_text_delta,
                                )
                            };
                            self.broker
                                .publish(
                                    &self.request_id,
                                    crate::broker::Event {
                                        message: Some(message),
                                        ..crate::broker::Event::default()
                                    },
                                )
                                .map_err(|error| error.to_string())
                        }
                        ProviderEvent::ToolCallDelta { call_id, delta } => {
                            if call_id.trim().is_empty() {
                                return Ok(());
                            }
                            let model_call_id = self.runtime.pass.model_call_id.clone();
                            self.broker
                                .publish(
                                    &self.request_id,
                                    crate::broker::Event {
                                        message: Some(crate::events::tool_call_delta(
                                            &call_id,
                                            &model_call_id,
                                            *delta,
                                        )),
                                        ..crate::broker::Event::default()
                                    },
                                )
                                .map_err(|error| error.to_string())
                        }
                        ProviderEvent::ToolInvocation(invocation) => {
                            self.tool_invocation(invocation).await
                        }
                        event => apply(
                            &mut self.runtime.pass,
                            &self.broker,
                            &self.request_id,
                            event,
                            std::time::Instant::now(),
                        )
                        .map_err(|error: ApplyError| error.to_string()),
                    }
                }
                StreamCommand::ExecResult(message) => self.exec_result(*message).await,
                StreamCommand::ExecControl(message) => self.exec_control(*message).await,
                StreamCommand::Metadata(input) => self.metadata(*input).await,
                StreamCommand::InteractionResult(response) => {
                    self.interaction_result(*response).await
                }
                StreamCommand::TimerFired {
                    kind,
                    exec_id,
                    message_id,
                    reason,
                } => self.timer_fired(&kind, &exec_id, message_id, &reason).await,
                StreamCommand::Compaction(event) => self.compaction_event(*event).await,
                StreamCommand::DelegationResult(result) => self.delegation_result(*result).await,
                StreamCommand::ProviderDone {
                    token,
                    model_call_id,
                    awaiting_user,
                } => {
                    let Some((status, current, conversation_id, turn_seq)) =
                        self.broker.with(&self.request_id, |s| {
                            (
                                s.status,
                                s.provider_token,
                                s.conversation_id.clone(),
                                s.turn_seq,
                            )
                        })
                    else {
                        return Ok(());
                    };
                    if token == 0 || current != token {
                        return Ok(());
                    }
                    let (
                        text,
                        reasoning,
                        signature,
                        signature_source,
                        item_id,
                        reasoning_status,
                        reasoning_summary,
                        finish_reason,
                        usage,
                        had_tool,
                        terminal_tool,
                        provider_pass,
                    ) = {
                        let pass = &self.runtime.pass;
                        (
                            pass.text.clone(),
                            pass.reasoning.clone(),
                            pass.signature.clone(),
                            pass.signature_source.clone(),
                            pass.item_id.clone(),
                            pass.status.clone(),
                            pass.summary.clone(),
                            pass.finish_reason.clone(),
                            pass.usage.clone(),
                            pass.tool_invocations > 0,
                            pass.terminal_tool_invocation,
                            pass.pass_count as i32,
                        )
                    };
                    // Go flushes the pass's visible assistant text before the
                    // done plan decides what follows it. A stream without a
                    // conversation has no history to flush into (in production
                    // the run always sets one).
                    if !conversation_id.trim().is_empty()
                        && (!text.trim().is_empty()
                            || (!had_tool
                                && has_replayable_reasoning(
                                    &reasoning,
                                    &signature,
                                    &signature_source,
                                )))
                    {
                        self.store
                            .append(
                                &conversation_id,
                                vec![assistant_text_entry(
                                    turn_seq,
                                    &self.request_id,
                                    &text,
                                    &reasoning,
                                    &signature,
                                    &signature_source,
                                    &item_id,
                                    &reasoning_status,
                                    &reasoning_summary,
                                )],
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    self.runtime.pass.end_pass();
                    self.broker
                        .with(&self.request_id, |s| s.provider_active = false);
                    if status.is_terminal() {
                        return Ok(());
                    }
                    let pending = self.runtime.bridges.count();
                    let existing = self.runtime.control.completion.clone();
                    let waits = pending > 0;
                    let facts = DoneFacts {
                        pending_bridges: pending,
                        awaiting_user,
                        finish_reason: &finish_reason,
                        had_tool,
                        existing_completion: existing.as_ref().map(|c| c.disposition),
                        terminal_tool,
                        text: &text,
                    };
                    let plan = done_plan(&facts);
                    let mut completion = PendingCompletion {
                        conversation_id: conversation_id.trim().to_owned(),
                        request_id: self.request_id.clone(),
                        turn_seq,
                        model_call_id,
                        provider_pass,
                        usage: Usage { ..usage },
                        disposition: Disposition::None,
                    };
                    if !waits && let Some(mut earlier) = self.runtime.control.completion.take() {
                        // The completion an earlier pass left is the one that
                        // ends the turn; this pass fills in what it lacks.
                        if earlier.model_call_id.trim().is_empty() {
                            earlier.model_call_id = completion.model_call_id.clone();
                        }
                        if earlier.provider_pass == 0 {
                            earlier.provider_pass = completion.provider_pass;
                        }
                        earlier.usage = completion.usage.clone();
                        completion = earlier;
                    }
                    let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(DoneAttempt::WaitForClient {
                        awaiting_user,
                        disposition,
                    }) = plan.first().copied()
                    {
                        self.runtime.control.remember_completion(PendingCompletion {
                            disposition,
                            ..completion.clone()
                        });
                        self.broker.set_phase(
                            &self.request_id,
                            if awaiting_user {
                                Phase::AwaitingUser
                            } else {
                                Phase::WaitingExternal
                            },
                        );
                        // Go records the pass's usage and token state for
                        // every well-ended pass, a waiting one included, and
                        // publishes the checkpoint after them: the driver's
                        // done consumption does both in that order.
                        requests.done.push(DoneRequest {
                            plan: Vec::new(),
                            completion,
                            finish_reason,
                            handled: Ok(Handled::Nothing),
                            outbound: vec![DoneOutbound::PublishCheckpoint],
                            failure: None,
                        });
                        return Ok(());
                    }
                    let mut end = PassEnd {
                        store: &self.store,
                        conversation_id: &completion.conversation_id,
                        request_id: &self.request_id,
                        turn_seq,
                        model_call_id: &completion.model_call_id,
                        finish_reason: &finish_reason,
                        text: &text,
                        request_max_tokens: self.runtime.recovery.request_max_tokens,
                        continuations: self.runtime.recovery.output_continuations,
                        outbound: Vec::new(),
                        failure: None,
                        appended: Vec::new(),
                    };
                    let handled = carry_out(&mut end, &plan, &completion);
                    self.runtime.recovery.output_continuations = end.continuations;
                    for item in &end.outbound {
                        if let DoneOutbound::RaiseOutputFloor(floor) = item {
                            self.runtime.recovery.max_output_tokens_floor = *floor;
                        }
                    }
                    let mut outbound = end.outbound;
                    let failure = end.failure;
                    if outbound.contains(&DoneOutbound::RequestResume) {
                        // Asking for another pass: the turn is looked at again.
                        self.runtime.control.request(ProviderAction::Resume);
                        let snapshot = Snapshot {
                            status,
                            provider_active: false,
                            pending_execs: self.runtime.bridges.execs.len(),
                            pending_interactions: self.runtime.bridges.interactions.len(),
                            awaiting_user,
                            compaction_pending: false,
                        };
                        match self.runtime.control.reconcile(&snapshot) {
                            Step::DriveProvider => outbound.push(DoneOutbound::DriveProvider),
                            Step::Phase(phase) => self.broker.set_phase(&self.request_id, phase),
                            Step::Complete(_) | Step::Nothing => {}
                        }
                    }
                    requests.done.push(DoneRequest {
                        plan,
                        completion,
                        finish_reason,
                        handled,
                        outbound,
                        failure,
                    });
                    Ok(())
                }
                StreamCommand::Cancel(intent) => self.cancel_intent(&intent),
            }
        })
    }

    fn finished(&mut self) -> bool {
        match self.broker.with(&self.request_id, |s| (s.status, s.phase)) {
            None => true,
            Some((status, phase)) => status.is_terminal() || phase.is_terminal(),
        }
    }

    fn failed(&mut self, _error: String) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// The tool a kind of exec is the client's running of (Go
/// `deriveToolNameFromPendingExec`).
fn tool_name_of_exec(kind: &str) -> &'static str {
    match kind.trim() {
        "read" => "Read",
        "write" => "Write",
        "delete" => "Delete",
        "glob" => "Glob",
        "grep" => "Grep",
        "diagnostics" => "ReadLints",
        "canvas_diagnostics" => "CanvasDiagnostics",
        "ls" => "Ls",
        "mcp" => "CallMcpTool",
        "list_mcp_resources" => "ListMcpResources",
        "read_mcp_resource" => "FetchMcpResource",
        "mcp_state" => "GetMcpTools",
        "shell" => "Shell",
        "write_shell_stdin" => "WriteShellStdin",
        "force_background_shell" => "ForceBackgroundShell",
        "force_background_subagent" => "ForceBackgroundSubagent",
        "fetch" => "Fetch",
        "record_screen" => "RecordScreen",
        "git_diff" => "GitDiff",
        "computer_use" => "ComputerUse",
        "conversation_search" => "SearchConversations",
        "subagent" => "Task",
        "subagent_await" => "SubagentAwait",
        _ => "Tool",
    }
}

impl StreamHandler {
    /// What the stream knows of itself, for history writes.
    fn identity(&self) -> (String, i64) {
        self.broker
            .with(&self.request_id, |s| {
                (s.conversation_id.clone(), s.turn_seq)
            })
            .unwrap_or_default()
    }

    /// Appends the pass's visible assistant text to the history, as Go
    /// `flushAssistantText` does ahead of a tool call. Nothing is written
    /// for blank text, nor for a stream without a conversation.
    fn flush_pass_text(&mut self) -> Result<(), String> {
        let (conversation_id, turn_seq) = self.identity();
        if conversation_id.trim().is_empty() {
            return Ok(());
        }
        if self.runtime.pass.text.trim().is_empty() {
            return Ok(());
        }
        let entry = {
            let pass = &self.runtime.pass;
            crate::entries::assistant_text_entry(
                turn_seq,
                &self.request_id,
                &pass.text,
                &pass.reasoning,
                &pass.signature,
                &pass.signature_source,
                &pass.item_id,
                &pass.status,
                &pass.summary,
            )
        };
        self.store
            .append(&conversation_id, vec![entry])
            .map_err(|error| error.to_string())?;
        self.runtime.pass.text.clear();
        Ok(())
    }

    /// Tells the client something it may draw.
    fn publish(&self, message: cursor_proto::agent::v1::AgentServerMessage) -> Result<(), String> {
        self.broker
            .publish(
                &self.request_id,
                crate::broker::Event {
                    message: Some(message),
                    ..crate::broker::Event::default()
                },
            )
            .map_err(|error| error.to_string())
    }

    /// Asks the driver to publish the checkpoint.
    fn request_checkpoint(&self) {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .run
            .push(RunRequest::PublishCheckpoint);
    }

    /// What the turn is to do now that something changed (Go
    /// `reconcileStream`): wait, drive the provider, complete, or nothing.
    fn reconcile(&mut self) {
        let Some((status, provider_active)) = self
            .broker
            .with(&self.request_id, |s| (s.status, s.provider_active))
        else {
            return;
        };
        let snapshot = Snapshot {
            status,
            provider_active,
            pending_execs: self.runtime.bridges.execs.len(),
            pending_interactions: self.runtime.bridges.interactions.len(),
            awaiting_user: false,
            compaction_pending: false,
        };
        match self.runtime.control.reconcile(&snapshot) {
            Step::DriveProvider => {
                self.requests
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drive_provider = true;
            }
            Step::Phase(phase) => self.broker.set_phase(&self.request_id, phase),
            Step::Complete(completion) => {
                self.requests
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .complete
                    .push(completion);
            }
            Step::Nothing => {}
        }
    }
}

impl StreamHandler {
    /// A provider pass finished a tool call (Go `handleToolInvocation` for
    /// the tools the client runs). The visible text is flushed first; then
    /// the call is checked, and either answered with an error at once or
    /// dispatched to the client.
    async fn tool_invocation(
        &mut self,
        mut invocation: crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        use crate::predispatch::{Call, Handler, Outcome};

        self.flush_pass_text()?;
        self.runtime.pass.tool_invoked();
        let tool = invocation.tool_name.trim().to_owned();
        let signature = crate::tool_signature::signature(&tool, &invocation.args_json);
        let mode = self
            .broker
            .with(&self.request_id, |s| s.mode)
            .unwrap_or(cursor_proto::agent::v1::AgentMode::Agent);
        // The Shell circuit opens on rejections, which the shell stream
        // port will observe; until then it is always shut.
        let circuit = crate::shell_circuit::Circuit::default();
        let decision = crate::predispatch::decide(
            Call {
                tool_name: &tool,
                signature: &signature,
                mode,
                subagent_type: "",
            },
            &circuit,
            &mut self.runtime.doom_loop,
        );
        if let Some(notice) = decision.notice {
            self.runtime.doom_notice = Some(notice);
        }
        match decision.outcome {
            Outcome::ShellBlocked(block) => {
                self.pre_dispatch_error(&invocation, None, &block.message)
                    .await?;
            }
            Outcome::RepeatStop(text) => {
                self.pre_dispatch_error(&invocation, None, &text).await?;
                self.runtime.pass.terminal_tool_invocation = true;
            }
            Outcome::NotAllowed(text) => {
                self.pre_dispatch_error(&invocation, None, &text).await?;
            }
            Outcome::Proceed { handler, .. } => match handler {
                Handler::Route(crate::tool::Route::Exec) => {
                    self.dispatch_exec(invocation).await?;
                }
                Handler::Route(crate::tool::Route::Interaction) => {
                    // Go `sanitizeCreatePlanInvocationForCurrentPlan`: a
                    // CreatePlan call whose conversation already carries a
                    // plan loses the name before the client ever sees it.
                    if tool == "CreatePlan" {
                        let (conversation_id, _) = self.identity();
                        let conversation = self.store.load(&conversation_id).unwrap_or(None);
                        let has_plan =
                            crate::checkpoint_projection::project_has_plan(conversation.as_ref());
                        match crate::create_plan_sanitize::sanitize(&invocation.args_json, has_plan)
                        {
                            Ok(Some(sanitized)) => {
                                invocation.args_json = sanitized;
                            }
                            Ok(None) => {}
                            Err(cause) => {
                                self.pre_dispatch_error(&invocation, None, &cause).await?;
                                return Ok(());
                            }
                        }
                    }
                    self.dispatch_interaction(invocation).await?;
                }
                Handler::Route(crate::tool::Route::LocalState) => {
                    self.local_state_invocation(&invocation).await?;
                }
                Handler::Route(crate::tool::Route::Unsupported) => {
                    let text = format!("unsupported tool invocation: {tool}");
                    self.pre_dispatch_error(&invocation, None, &text).await?;
                    // A tool that does not exist is deterministic: the turn
                    // ends rather than resuming into the same call forever.
                    self.runtime.pass.terminal_tool_invocation = true;
                }
                // Questions, local state and native tools are the
                // interaction unit's; a call of one is answered with an
                // error rather than left waiting, so the turn can go on.
                _ => {
                    let text = format!("unsupported tool invocation: {tool}");
                    self.pre_dispatch_error(&invocation, None, &text).await?;
                    self.runtime.pass.terminal_tool_invocation = true;
                }
            },
        }
        Ok(())
    }

    /// A call that never reaches the client is answered with its error, as
    /// Go `completePreDispatchToolError`: the call is written and shown as
    /// started if it was not yet, the error is its result, and the turn is
    /// looked at again.
    async fn pre_dispatch_error(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
        started: Option<cursor_proto::agent::v1::ToolCall>,
        cause: &str,
    ) -> Result<(), String> {
        let (conversation_id, turn_seq) = self.identity();
        if invocation.call_id.trim().is_empty() {
            return Err(cause.to_owned());
        }
        let started = started.or_else(|| {
            crate::started_tool_call::build(
                &invocation.call_id,
                &invocation.tool_name,
                &invocation.args_json,
            )
        });
        let model_call_id = self.runtime.pass.model_call_id.clone();
        if !conversation_id.trim().is_empty()
            && let Some(call) = &started
        {
            let protojson = cursor_proto::to_json(call)
                .map_err(|error| error.to_string())?
                .to_string();
            let pass = &self.runtime.pass;
            self.store
                .append(
                    &conversation_id,
                    vec![crate::entries::tool_call_entry(
                        turn_seq,
                        &self.request_id,
                        &invocation.call_id,
                        &invocation.tool_name,
                        &pass.reasoning,
                        &pass.signature,
                        &pass.signature_source,
                        &pass.item_id,
                        &pass.status,
                        &pass.summary,
                        &invocation.provider_item_id,
                        &invocation.provider_call_id,
                        &invocation.provider_status,
                        &protojson,
                    )],
                )
                .map_err(|error| error.to_string())?;
        }
        self.publish(crate::events::tool_call_started(
            &invocation.call_id,
            &model_call_id,
            started,
        ))?;
        let text = crate::predispatch::pre_dispatch_error_text(&invocation.tool_name, cause, false);
        let reasoning = self.runtime.pass.reasoning.clone();
        self.append_tool_result(
            &invocation.call_id,
            invocation.tool_name.trim(),
            &invocation.args_json,
            &text,
            &reasoning,
            None,
        )?;
        self.publish(crate::events::tool_call_completed(
            &invocation.call_id,
            &model_call_id,
            None,
        ))?;
        self.request_checkpoint();
        self.reconcile();
        Ok(())
    }

    /// The tool result entry, with a repeat warning attached when one is
    /// due (Go `appendToolResult`).
    fn append_tool_result(
        &mut self,
        tool_call_id: &str,
        tool_name: &str,
        args_json: &str,
        result_text: &str,
        reasoning_content: &str,
        tool_call: Option<&cursor_proto::agent::v1::ToolCall>,
    ) -> Result<(), String> {
        let (conversation_id, turn_seq) = self.identity();
        if conversation_id.trim().is_empty() {
            return Ok(());
        }
        let notice = self.runtime.doom_notice.take();
        let mut text = result_text.trim().to_owned();
        if let Some(notice) = notice {
            if text.is_empty() {
                text = notice;
            } else {
                text = format!("{text}\n{notice}");
            }
        }
        let protojson = match tool_call {
            Some(call) => Some(
                cursor_proto::to_json(call)
                    .map_err(|error| error.to_string())?
                    .to_string(),
            ),
            None => None,
        };
        self.store
            .append(
                &conversation_id,
                vec![crate::entries::tool_result_entry(
                    turn_seq,
                    &self.request_id,
                    tool_call_id,
                    tool_name,
                    args_json,
                    &text,
                    reasoning_content,
                    protojson.as_deref().unwrap_or(""),
                )],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

impl StreamHandler {
    /// A call the client runs: it is written, shown as started, and the
    /// instruction is sent, in the order Go does it for the tool
    /// (`handleToolInvocation`'s exec path).
    async fn dispatch_exec(
        &mut self,
        invocation: crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        let (conversation_id, turn_seq) = self.identity();
        let model_call_id = self.runtime.pass.model_call_id.clone();
        let started = crate::started_tool_call::build(
            &invocation.call_id,
            &invocation.tool_name,
            &invocation.args_json,
        );
        if !conversation_id.trim().is_empty()
            && let Some(call) = &started
        {
            let protojson = cursor_proto::to_json(call)
                .map_err(|error| error.to_string())?
                .to_string();
            let pass = &self.runtime.pass;
            self.store
                .append(
                    &conversation_id,
                    vec![crate::entries::tool_call_entry(
                        turn_seq,
                        &self.request_id,
                        &invocation.call_id,
                        &invocation.tool_name,
                        &pass.reasoning,
                        &pass.signature,
                        &pass.signature_source,
                        &pass.item_id,
                        &pass.status,
                        &pass.summary,
                        &invocation.provider_item_id,
                        &invocation.provider_call_id,
                        &invocation.provider_status,
                        &protojson,
                    )],
                )
                .map_err(|error| error.to_string())?;
        }
        let buffered = crate::tool::should_buffer_exec_dispatch(&invocation.tool_name);
        let suppressed = crate::tool::should_suppress_started(
            &invocation.tool_name,
            &invocation.call_id,
            &self.runtime.partial_tool_call_ids,
        );
        if !buffered && !suppressed {
            self.publish(crate::events::tool_call_started(
                &invocation.call_id,
                &model_call_id,
                started.clone(),
            ))?;
        }
        // A Task in multitask mode is tried as a delegation aggregate
        // first; only what delegation declines takes the native subagent
        // path (Go's order in `executeToolCallDispatch`).
        if invocation.tool_name.trim() == "Task" {
            match self.try_start_delegated_task(&invocation) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => {
                    return self.pre_dispatch_error(&invocation, started, &error).await;
                }
            }
        }
        let call = crate::bridge::ToolInvocation {
            call_id: invocation.call_id.clone(),
            name: invocation.tool_name.clone(),
            arguments: invocation.args_json.clone(),
        };
        let opened = self
            .runtime
            .exec_bridge
            .open_in(&crate::bridge::OpenContext::default(), &call);
        let (server, mut pending) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                let invalid = matches!(error, crate::bridge::OpenError::Arguments { .. });
                let cause = error.to_string();
                let text = crate::predispatch::pre_dispatch_error_text(
                    &invocation.tool_name,
                    &cause,
                    invalid,
                );
                return self.pre_dispatch_error(&invocation, started, &text).await;
            }
        };
        {
            let pass = &self.runtime.pass;
            pending.model_call_id = pass.model_call_id.clone();
            pending.reasoning_content = pass.reasoning.clone();
            pending.reasoning_signature = pass.signature.clone();
            pending.reasoning_signature_source = pass.signature_source.clone();
            pending.provider_pass = pass.pass_count as i32;
        }
        self.runtime
            .bridges
            .execs
            .insert(pending.exec_id.clone(), pending.clone());
        // Go's order, for a buffered tool: the instruction, then the started
        // card, then the checkpoint. Otherwise the started card went first
        // and the checkpoint precedes the instruction; since the checkpoint
        // is the driver's and waits for its blobs either way, only the
        // instruction and the card keep their relative order here.
        if buffered {
            self.publish(server)?;
            self.publish(crate::events::tool_call_started(
                &invocation.call_id,
                &model_call_id,
                started.clone(),
            ))?;
        } else {
            self.publish(server)?;
        }
        if !conversation_id.trim().is_empty() {
            use time::format_description::well_known::Rfc3339;
            let opened_at = pending
                .opened_at
                .and_then(|at| {
                    time::OffsetDateTime::from_unix_timestamp_nanos(
                        at.duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos() as i128,
                    )
                    .ok()
                })
                .and_then(|at| at.format(&Rfc3339).ok())
                .unwrap_or_default();
            let mut value = serde_json::Map::new();
            value.insert("tool_call_id".into(), pending.tool_call_id.clone().into());
            value.insert("message_id".into(), pending.message_id.into());
            value.insert("exec_id".into(), pending.exec_id.clone().into());
            value.insert("exec_kind".into(), pending.kind.into());
            value.insert("provider_pass".into(), pending.provider_pass.into());
            value.insert("tool_name".into(), tool_name_of_exec(pending.kind).into());
            value.insert("model_call_id".into(), pending.model_call_id.clone().into());
            value.insert("buffered".into(), buffered.into());
            value.insert("started_emitted".into(), (!suppressed).into());
            value.insert(
                "dispatch_order".into(),
                if buffered {
                    "exec_then_started_then_checkpoint"
                } else {
                    "started_then_checkpoint_then_exec"
                }
                .into(),
            );
            value.insert("opened_at".into(), opened_at.into());
            self.store
                .append(
                    &conversation_id,
                    vec![crate::cancel::metadata_entry(
                        turn_seq,
                        &self.request_id,
                        "exec_dispatch",
                        &serde_json::Value::Object(value),
                    )],
                )
                .map_err(|error| error.to_string())?;
        }
        self.request_checkpoint();
        Ok(())
    }

    /// The client answered an instruction (Go `handleExecResult` for a
    /// stream whose execs the bridge here opened).
    async fn exec_result(
        &mut self,
        message: cursor_proto::agent::v1::ExecClientMessage,
    ) -> Result<(), String> {
        use cursor_proto::agent::v1::exec_client_message::Message as Answer;

        let exists = self.broker.with(&self.request_id, |s| s.turn_seq).is_some();
        if !exists {
            return Err(format!("request is not active: {}", self.request_id));
        }
        // exec_id is the stable identity; the message id is transport
        // metadata, used only when no exec id was given.
        let pending = if !message.exec_id.trim().is_empty() {
            self.runtime
                .bridges
                .execs
                .get(message.exec_id.trim())
                .cloned()
        } else if message.id != 0 {
            self.runtime
                .bridges
                .execs
                .values()
                .find(|exec| exec.message_id == message.id)
                .cloned()
        } else {
            None
        };
        let Some(pending) = pending else {
            // A reconnecting client may resend the answer of an exec that
            // completed already; backgrounded work is the metadata unit's.
            if self
                .runtime
                .bridges
                .recently_completed_exec(message.id, std::time::Instant::now())
            {
                return Ok(());
            }
            return Err(crate::exec_result::Missing::NOT_FOUND_ERROR.to_owned());
        };
        let applied =
            crate::bridge::results::apply(&message, &pending).map_err(|error| error.to_string())?;
        if let Some(delta) = &applied.output_delta {
            self.publish(crate::events::shell_output_delta(delta.clone()))?;
        }
        if !applied.terminal {
            // Streaming progress is kept on the pending exec (Go
            // `applyExecProgress`); the watchdogs are the timer unit's, and
            // the output buffers go with the background-shell port.
            if let Some(Answer::ShellStream(stream)) = &message.message
                && let Some(exec) = self.runtime.bridges.execs.get_mut(&pending.exec_id)
            {
                use cursor_proto::agent::v1::shell_stream::Event;
                exec.stream_state = match stream.event.as_ref() {
                    Some(Event::Stdout(_)) | Some(Event::Stderr(_)) => "streaming".into(),
                    Some(Event::Start(_)) => "started".into(),
                    Some(Event::Backgrounded(_)) => "backgrounded".into(),
                    Some(Event::Exit(_)) => "exited".into(),
                    Some(Event::Rejected(_)) => "rejected".into(),
                    Some(Event::PermissionDenied(_)) => "permission_denied".into(),
                    Some(Event::SandboxUnsupported(_)) => "sandbox_unsupported".into(),
                    _ => exec.stream_state.clone(),
                };
            }
            return Ok(());
        }
        // Terminal: the exec is done, its result is written, the client is
        // shown the finished call, and the turn is looked at again.
        self.runtime.bridges.exec_completed(
            &pending.exec_id,
            pending.message_id,
            std::time::Instant::now(),
        );
        let finished = crate::exec_result::Finished {
            kind: pending.kind,
            has_tool_call: applied.call.is_some(),
            result_tool_call_id: &pending.tool_call_id,
            pending_tool_call_id: &pending.tool_call_id,
            payload: &applied.payload,
            shell_backgrounded: false,
            subagent_failed: false,
        };
        let planned = crate::exec_result::plan(finished);
        let tool_name = tool_name_of_exec(pending.kind);
        match planned.record {
            crate::exec_result::Record::Call { .. } => {
                self.append_tool_result(
                    &pending.tool_call_id,
                    tool_name,
                    &pending.arguments,
                    &applied.payload,
                    &pending.reasoning_content,
                    applied.call.as_ref(),
                )?;
            }
            crate::exec_result::Record::Payload { .. } => {
                self.append_tool_result(
                    &pending.tool_call_id,
                    tool_name,
                    &pending.arguments,
                    &applied.payload,
                    &pending.reasoning_content,
                    None,
                )?;
            }
            crate::exec_result::Record::Nothing => {}
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            applied.call.clone(),
        ))?;
        self.request_checkpoint();
        self.reconcile();
        Ok(())
    }

    /// The client reported on an instruction's transport (Go
    /// `handleExecControl` for a stream whose execs the bridge here opened).
    async fn exec_control(
        &mut self,
        message: cursor_proto::agent::v1::ExecClientControlMessage,
    ) -> Result<(), String> {
        use cursor_proto::agent::v1::exec_client_control_message::Message as Report;

        let control = match &message.message {
            Some(Report::StreamClose(close)) => {
                crate::exec_control::Control::StreamClose { id: close.id }
            }
            Some(Report::Throw(thrown)) => crate::exec_control::Control::Throw { id: thrown.id },
            Some(Report::Heartbeat(heartbeat)) => {
                crate::exec_control::Control::Heartbeat { id: heartbeat.id }
            }
            None => crate::exec_control::Control::Other,
        };
        let exists = self.broker.with(&self.request_id, |s| s.turn_seq).is_some();
        if !exists {
            if control.is_stale_noise() {
                return Ok(());
            }
            return Err(format!("request is not active: {}", self.request_id));
        }
        // Control messages carry no exec id; the message id is all they
        // know (Go `selectPendingExecByControl`).
        let message_id = control.message_id().unwrap_or(0);
        let pending = self
            .runtime
            .bridges
            .execs
            .values()
            .find(|exec| exec.message_id == message_id)
            .cloned();
        let Some(pending) = pending else {
            let recently = self
                .runtime
                .bridges
                .recently_completed_exec(message_id, std::time::Instant::now());
            if crate::exec_control::ignores_missing_control(control, |_| recently) {
                return Ok(());
            }
            return Err("pending exec not found for control message".to_owned());
        };
        // A shell's control channel is how its activity is told (Go
        // `applyExecControlProgress`); the activity timestamps go with the
        // shell memory port, the state is kept here.
        if pending.kind == "shell"
            && matches!(control, crate::exec_control::Control::Throw { .. })
            && let Some(exec) = self.runtime.bridges.execs.get_mut(&pending.exec_id)
        {
            exec.stream_state = "throw".into();
        }
        let applied = crate::bridge::results::control(&message, &pending)
            .map_err(|error| error.to_string())?;
        if !applied.terminal {
            if crate::exec_control::recovers_on_stream_close(control, pending.kind)
                && let Some(exec) = self.runtime.bridges.execs.get_mut(&pending.exec_id)
            {
                // One-shot execs ack with a close before their result; the
                // recovery that asks again is the timer unit's.
                exec.stream_state = "transport_closed".into();
            }
            // A closing shell stream is observed for a while before it is
            // called dead; that observation is the shell unit's.
            return Ok(());
        }
        // Terminal: the control channel ended the tool. Its payload is the
        // result, and a tool_control metadata entry records it (Go
        // `handleExecControl`'s terminal order).
        self.runtime.bridges.exec_completed(
            &pending.exec_id,
            pending.message_id,
            std::time::Instant::now(),
        );
        if !applied.payload.trim().is_empty() {
            self.append_tool_result(
                &pending.tool_call_id,
                tool_name_of_exec(pending.kind),
                &pending.arguments,
                &applied.payload,
                &pending.reasoning_content,
                None,
            )?;
            let (conversation_id, turn_seq) = self.identity();
            if !conversation_id.trim().is_empty() {
                let entry = crate::cancel::metadata_entry(
                    turn_seq,
                    &self.request_id,
                    "tool_control",
                    &serde_json::json!({
                        "tool_call_id": pending.tool_call_id,
                        "payload": applied.payload,
                    }),
                );
                self.store
                    .append(&conversation_id, vec![entry])
                    .map_err(|error| error.to_string())?;
            }
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            None,
        ))?;
        self.request_checkpoint();
        self.reconcile();
        Ok(())
    }

    /// A metadata message that does not drive the provider (Go
    /// `handleMetadataIntent` for a stream whose history is here). The
    /// carry-forward of the summary collapses to nothing: the store here is
    /// the single record Go copies back into, so only the checkpoint
    /// publish remains of the explicit-mode tail.
    async fn metadata(&mut self, input: MetadataInput) -> Result<(), String> {
        use cursor_proto::agent::v1::conversation_action::Action;

        let exists = self.broker.with(&self.request_id, |s| s.turn_seq).is_some();
        if !exists {
            if input.has_explicit_mode || input.starts_run {
                return Err(format!(
                    "metadata intent requires active request context: {}",
                    self.request_id
                ));
            }
            return Ok(());
        }
        // What the message reports about work sent to the background: a
        // shell is remembered once (Go `recordBackgroundShellActionMemory`),
        // a subagent's pending execs are marked (Go
        // `observeBackgroundSubagentAction`).
        let action = input.client_message.as_ref().and_then(|message| {
            if let Some(
                cursor_proto::agent::v1::agent_client_message::Message::ConversationAction(action),
            ) = &message.message
            {
                action.action.as_ref()
            } else {
                None
            }
        });
        let mut background_shell = None;
        let mut background_subagent = None;
        let mut completions = Vec::new();
        match action {
            Some(Action::BackgroundShellAction(action)) => {
                let tool_call_id = action.tool_call_id.trim().to_owned();
                if !tool_call_id.is_empty() {
                    let is_new = self
                        .runtime
                        .background_shell_actions
                        .insert(tool_call_id.clone());
                    background_shell = Some((tool_call_id, is_new));
                }
            }
            Some(Action::BackgroundSubagentAction(action)) => {
                let tool_call_id = action.tool_call_id.trim().to_owned();
                if !tool_call_id.is_empty() {
                    for exec in self.runtime.bridges.execs.values_mut() {
                        if exec.kind == "subagent" && exec.tool_call_id.trim() == tool_call_id {
                            exec.stream_state = "backgrounded".into();
                        }
                    }
                    background_subagent = Some((tool_call_id, true));
                }
            }
            Some(Action::BackgroundTaskCompletionAction(action)) => {
                for completion in &action.completions {
                    completions.push(Some(crate::entries::TaskCompletion {
                        task_id: &completion.task_id,
                        kind: cursor_proto::agent::v1::BackgroundTaskKind::try_from(
                            completion.kind,
                        )
                        .map(|kind| kind.as_str_name())
                        .unwrap_or(""),
                        status: cursor_proto::agent::v1::BackgroundTaskStatus::try_from(
                            completion.status,
                        )
                        .map(|status| status.as_str_name())
                        .unwrap_or(""),
                        reason: cursor_proto::agent::v1::BackgroundTaskCompletionReason::try_from(
                            completion.reason,
                        )
                        .map(|reason| reason.as_str_name())
                        .unwrap_or(""),
                        title: &completion.title,
                        detail: completion.detail.as_deref(),
                        output_path: completion.output_path.as_deref(),
                        thread_id: completion.thread_id.as_deref(),
                    }));
                }
            }
            _ => {}
        }
        let (conversation_id, turn_seq) = self.identity();
        let model_call_id = self.runtime.pass.model_call_id.clone();
        let facts = crate::metadata_intent::Facts {
            kind: &input.kind,
            starts_run: input.starts_run,
            has_explicit_mode: input.has_explicit_mode,
            mode: input.mode,
            mode_source: &input.mode_source,
            turn_seq,
            request_id: &self.request_id,
            checkpoint_initialized: self.checkpoint_initialized,
            background_shell: background_shell
                .as_ref()
                .map(|(id, is_new)| (id.as_str(), *is_new)),
            background_subagent: background_subagent
                .as_ref()
                .map(|(id, is_new)| (id.as_str(), *is_new)),
            completions: &completions,
            current_model_call_id: &model_call_id,
        };
        let planned = crate::metadata_intent::plan(&facts)?;
        if let Some(mode) = planned.set_mode {
            self.broker.with(&self.request_id, |s| s.mode = mode);
        }
        if !planned.entries.is_empty() && !conversation_id.trim().is_empty() {
            self.store
                .append(&conversation_id, planned.entries)
                .map_err(|error| error.to_string())?;
        }
        if let Some(alias) = planned.conversation_mode
            && !conversation_id.trim().is_empty()
        {
            self.store
                .update_meta(&conversation_id, |conversation| {
                    conversation.mode = alias.into();
                    Ok(())
                })
                .map_err(|error| error.to_string())?;
        }
        if planned.publish_checkpoint {
            self.request_checkpoint();
        }
        Ok(())
    }

    /// A call the user answers: it is written and shown as started like any
    /// other, then the checkpoint and the query go out in Go's order
    /// (`handleInteractionToolInvocation`).
    /// A local-state tool invocation (Go `handleLocalStateToolInvocation`):
    /// executed in process and completed at once.
    async fn local_state_invocation(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        match invocation.tool_name.trim() {
            "TodoWrite" => self.todo_write_invocation(invocation).await,
            "ReadTodos" => self.read_todos_invocation(invocation).await,
            other => Err(format!("unsupported local state tool: {other}")),
        }
    }

    /// Go `completeImmediateToolResult`: the result is written and shown,
    /// the checkpoint is requested and the turn is looked at again. Go
    /// syncs the summary carry-forward in between; in Rust the store is
    /// written directly, so there is nothing to sync.
    async fn complete_immediate_tool_result(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
        result_text: &str,
        tool_call: cursor_proto::agent::v1::ToolCall,
    ) -> Result<(), String> {
        let reasoning = self.runtime.pass.reasoning.clone();
        self.append_tool_result(
            &invocation.call_id,
            invocation.tool_name.trim(),
            &invocation.args_json,
            result_text,
            &reasoning,
            Some(&tool_call),
        )?;
        let model_call_id = self.runtime.pass.model_call_id.clone();
        self.publish(crate::events::tool_call_completed(
            &invocation.call_id,
            &model_call_id,
            Some(tool_call),
        ))?;
        self.request_checkpoint();
        self.reconcile();
        Ok(())
    }

    /// Go `handleTodoWriteToolInvocation`: a decode error completes with an
    /// empty-args call; afterwards `args.Merge` always carries the merge
    /// that was effectively applied, whichever way the call ends.
    async fn todo_write_invocation(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        use cursor_proto::agent::v1 as agent;
        let (mut args, merge_set) =
            match crate::todo_args::decode_update_todos(&invocation.args_json) {
                Ok(decoded) => decoded,
                Err(error) => {
                    let result = crate::state_tools::build_update_todos_error_result(&error);
                    let text = crate::state_tools::summarize_update_todos_result(Some(&result));
                    let call = crate::state_tools::build_update_todos_tool_call(
                        agent::UpdateTodosArgs::default(),
                        result,
                    );
                    return self
                        .complete_immediate_tool_result(invocation, &text, call)
                        .await;
                }
            };
        let (conversation_id, _) = self.identity();
        let conversation = self
            .store
            .load(&conversation_id)
            .map_err(|error| error.to_string())?;
        // Go tolerates a nil conversation as an empty structured state.
        let existing = match &conversation {
            Some(conversation) => crate::checkpoint_projection::project_todos(conversation)?,
            None => Vec::new(),
        };
        args.merge =
            crate::todo_update::should_merge(&existing, &args.todos, args.merge, merge_set);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_millis() as i64)
            .unwrap_or(0);
        let result =
            match crate::todo_update::decide(&existing, &args.todos, args.merge, merge_set, now) {
                crate::todo_update::Outcome::Error(message) => {
                    crate::state_tools::build_update_todos_error_result(&message)
                }
                crate::todo_update::Outcome::Success { todos, merged } => {
                    crate::state_tools::build_update_todos_success_result(todos, merged)
                }
            };
        let text = crate::state_tools::summarize_update_todos_result(Some(&result));
        let call = crate::state_tools::build_update_todos_tool_call(args, result);
        self.complete_immediate_tool_result(invocation, &text, call)
            .await
    }

    /// Go `handleReadTodosToolInvocation`.
    async fn read_todos_invocation(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        use cursor_proto::agent::v1 as agent;
        let args = match crate::todo_args::decode_read_todos(&invocation.args_json) {
            Ok(args) => args,
            Err(error) => {
                let result = crate::state_tools::build_read_todos_error_result(&error);
                let text = crate::state_tools::summarize_read_todos_result(Some(&result));
                let call = crate::state_tools::build_read_todos_tool_call(
                    agent::ReadTodosArgs::default(),
                    result,
                );
                return self
                    .complete_immediate_tool_result(invocation, &text, call)
                    .await;
            }
        };
        let (conversation_id, _) = self.identity();
        let conversation = self
            .store
            .load(&conversation_id)
            .map_err(|error| error.to_string())?;
        // Go tolerates a nil conversation as an empty structured state.
        let existing = match &conversation {
            Some(conversation) => crate::checkpoint_projection::project_todos(conversation)?,
            None => Vec::new(),
        };
        let filtered =
            crate::state_tools::filter_todo_items(&existing, &args.status_filter, &args.id_filter);
        let result = crate::state_tools::build_read_todos_result_success(filtered);
        let text = crate::state_tools::summarize_read_todos_result(Some(&result));
        let call = crate::state_tools::build_read_todos_tool_call(args, result);
        self.complete_immediate_tool_result(invocation, &text, call)
            .await
    }

    async fn dispatch_interaction(
        &mut self,
        invocation: crate::provider_event::ToolInvocation,
    ) -> Result<(), String> {
        let (conversation_id, turn_seq) = self.identity();
        let model_call_id = self.runtime.pass.model_call_id.clone();
        let started = crate::started_tool_call::build(
            &invocation.call_id,
            &invocation.tool_name,
            &invocation.args_json,
        );
        if !conversation_id.trim().is_empty()
            && let Some(call) = &started
        {
            let protojson = cursor_proto::to_json(call)
                .map_err(|error| error.to_string())?
                .to_string();
            let pass = &self.runtime.pass;
            self.store
                .append(
                    &conversation_id,
                    vec![crate::entries::tool_call_entry(
                        turn_seq,
                        &self.request_id,
                        &invocation.call_id,
                        &invocation.tool_name,
                        &pass.reasoning,
                        &pass.signature,
                        &pass.signature_source,
                        &pass.item_id,
                        &pass.status,
                        &pass.summary,
                        &invocation.provider_item_id,
                        &invocation.provider_call_id,
                        &invocation.provider_status,
                        &protojson,
                    )],
                )
                .map_err(|error| error.to_string())?;
        }
        let suppressed = crate::tool::should_suppress_started(
            &invocation.tool_name,
            &invocation.call_id,
            &self.runtime.partial_tool_call_ids,
        );
        if !suppressed {
            self.publish(crate::events::tool_call_started(
                &invocation.call_id,
                &model_call_id,
                started.clone(),
            ))?;
        }
        let call = crate::bridge::ToolInvocation {
            call_id: invocation.call_id.clone(),
            name: invocation.tool_name.clone(),
            arguments: invocation.args_json.clone(),
        };
        let (server, mut pending) = match self.runtime.interaction_bridge.open(&call) {
            Ok(opened) => opened,
            Err(error) => {
                let cause = error.to_string();
                return self.pre_dispatch_error(&invocation, started, &cause).await;
            }
        };
        {
            let pass = &self.runtime.pass;
            pending.model_call_id = pass.model_call_id.clone();
            pending.reasoning_content = pass.reasoning.clone();
            pending.provider_pass = pass.pass_count as i32;
            pending.args_json = invocation.args_json.clone();
        }
        let interaction_id = pending.interaction_id();
        self.runtime
            .bridges
            .interactions
            .insert(interaction_id.clone(), pending);
        // The checkpoint goes before the query; it is the driver's and waits
        // for its blobs either way. The answer's timeout is the timer
        // unit's.
        self.request_checkpoint();
        if let Err(error) = self.publish(server) {
            self.runtime.bridges.interactions.remove(&interaction_id);
            return Err(error);
        }
        Ok(())
    }

    /// The client answered a question it was asked (Go
    /// `handleInteractionResult` for a stream whose questions the bridge
    /// here opened).
    async fn interaction_result(
        &mut self,
        response: cursor_proto::agent::v1::InteractionResponse,
    ) -> Result<(), String> {
        let exists = self.broker.with(&self.request_id, |s| s.turn_seq).is_some();
        if !exists {
            return Err(format!("request is not active: {}", self.request_id));
        }
        let interaction_id = format!("{}", response.id);
        let Some(pending) = self
            .runtime
            .bridges
            .interactions
            .get(&interaction_id)
            .cloned()
        else {
            let recently = self
                .runtime
                .bridges
                .recently_completed_interaction(&interaction_id, std::time::Instant::now());
            if let Some(error) = crate::interaction_result::missing_error(recently) {
                return Err(error.to_owned());
            }
            return Ok(());
        };
        // An answer for a pass the turn has left is counted as completed and
        // dropped (Go `ignoreStaleInteractionProviderPass`).
        if self.runtime.bridges.drop_stale_interaction(
            &interaction_id,
            pending.provider_pass,
            self.runtime.pass.pass_count as i32,
            std::time::Instant::now(),
        ) {
            return Ok(());
        }
        let outcome = crate::bridge::interaction::apply(&response, &pending);
        let (payload, call) = match outcome {
            crate::bridge::interaction::Outcome::Done { payload, call } => (payload, Some(*call)),
            crate::bridge::interaction::Outcome::Approved(_) => {
                // The user let the web work happen; what does it is the web
                // execution layer, which is not ported yet. The tool is
                // answered with the gap rather than left waiting.
                (
                    "web execution backend is not available in this build".to_owned(),
                    None,
                )
            }
        };
        self.runtime
            .bridges
            .interaction_completed(&interaction_id, std::time::Instant::now());
        let tool_name = crate::pending::tool_for_interaction(&pending.kind);
        let planned = crate::interaction_result::plan(
            &pending.kind,
            call.is_some(),
            &pending.tool_call_id,
            &pending.tool_call_id,
            &payload,
        );
        match planned.record {
            crate::exec_result::Record::Call { .. } => {
                self.append_tool_result(
                    &pending.tool_call_id,
                    tool_name,
                    &pending.args_json,
                    &payload,
                    &pending.reasoning_content,
                    call.as_ref(),
                )?;
            }
            crate::exec_result::Record::Payload { .. } => {
                self.append_tool_result(
                    &pending.tool_call_id,
                    tool_name,
                    &pending.args_json,
                    &payload,
                    &pending.reasoning_content,
                    None,
                )?;
            }
            crate::exec_result::Record::Nothing => {}
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            call.clone(),
        ))?;
        self.request_checkpoint();
        // All but a plan resume by themselves; a plan waits for the user to
        // say what is next (Go `shouldAutoResumeAfterInteraction`).
        if planned.complete_after {
            let (conversation_id, turn_seq) = self.identity();
            self.runtime.control.remember_completion(PendingCompletion {
                conversation_id,
                request_id: self.request_id.clone(),
                turn_seq,
                model_call_id: pending.model_call_id.clone(),
                provider_pass: pending.provider_pass,
                usage: crate::turn::Usage::default(),
                disposition: crate::turn::Disposition::CompleteAfterExternal,
            });
        }
        self.reconcile();
        Ok(())
    }

    /// A timer the stream scheduled fired (Go `handleTimerEvent`; only the
    /// interaction timeout is ported so far, the shell and recovery timers
    /// are their own units).
    /// A timer the stream scheduled fired (Go `handleTimerEvent`; the shell,
    /// recovery, retry and orphan timers are their own units).
    async fn timer_fired(
        &mut self,
        kind: &str,
        exec_id: &str,
        message_id: u32,
        reason: &str,
    ) -> Result<(), String> {
        match kind.trim() {
            "interaction_timeout" => self.interaction_timed_out(exec_id, reason).await,
            "exec_watchdog" => self.exec_watchdog_fired(exec_id, message_id, reason).await,
            "turn_stale" => self.turn_stale_fired().await,
            "orphan_cancel" => self.orphan_cancel_fired(reason).await,
            "non_streaming_recovery" => {
                self.non_streaming_recovery_fired(exec_id, message_id).await
            }
            "provider_retry" => {
                // A retry that comes due while the provider runs, the stream
                // is over, the client is still being waited on, or nothing
                // was asked any more has nothing to do (Go
                // `handleProviderRetryTimer`).
                let (terminal, provider_active) = self
                    .broker
                    .with(&self.request_id, |s| {
                        (s.status.is_terminal(), s.provider_active)
                    })
                    .unwrap_or((true, false));
                if terminal
                    || provider_active
                    || self.runtime.control.action != ProviderAction::Resume
                    || self.runtime.bridges.count() > 0
                {
                    return Ok(());
                }
                self.reconcile();
                Ok(())
            }
            "checkpoint_blobs" => {
                // The blob writes the client never confirmed are the
                // driver's to give up on; the actor only forwards the firing.
                self.requests
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .run
                    .push(crate::service_run_effects::RunRequest::CheckpointBlobsTimedOut);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The question the user never answered is answered for them (Go
    /// `recoverStaleInteractionWithoutResponse`): a timeout is its result,
    /// the recovery is recorded, and the turn goes on.
    async fn interaction_timed_out(
        &mut self,
        interaction_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let interaction_id = interaction_id.trim();
        if interaction_id.is_empty() {
            return Ok(());
        }
        let terminal = self
            .broker
            .with(&self.request_id, |s| s.status.is_terminal())
            .unwrap_or(true);
        let pending = self
            .runtime
            .bridges
            .interactions
            .get(interaction_id)
            .cloned();
        let Some(pending) = pending else {
            return Ok(());
        };
        if terminal {
            return Ok(());
        }
        self.runtime
            .bridges
            .interaction_completed(interaction_id, std::time::Instant::now());
        let reason = if reason.trim().is_empty() {
            "等待用户输入超时"
        } else {
            reason.trim()
        };
        let payload =
            crate::interaction_result::timeout_payload(interaction_id, &pending.kind, reason);
        self.append_tool_result(
            &pending.tool_call_id,
            crate::pending::tool_for_interaction(&pending.kind),
            &pending.args_json,
            &payload,
            &pending.reasoning_content,
            None,
        )?;
        let (conversation_id, turn_seq) = self.identity();
        if !conversation_id.trim().is_empty() {
            let entry = crate::cancel::metadata_entry(
                turn_seq,
                &self.request_id,
                "interaction_watchdog_recovery",
                &serde_json::json!({
                    "tool_call_id": pending.tool_call_id,
                    "interaction_id": interaction_id,
                    "kind": pending.kind.trim(),
                    "reason": reason,
                }),
            );
            self.store
                .append(&conversation_id, vec![entry])
                .map_err(|error| error.to_string())?;
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            None,
        ))?;
        self.request_checkpoint();
        if !crate::pending::resumes_after_interaction(&pending.kind) {
            let (conversation_id, turn_seq) = self.identity();
            self.runtime.control.remember_completion(PendingCompletion {
                conversation_id,
                request_id: self.request_id.clone(),
                turn_seq,
                model_call_id: pending.model_call_id.clone(),
                provider_pass: pending.provider_pass,
                usage: crate::turn::Usage::default(),
                disposition: crate::turn::Disposition::CompleteAfterExternal,
            });
        }
        self.reconcile();
        Ok(())
    }

    /// The watchdog of an exec that never answered went off (Go
    /// `recoverStaleExecWithoutTerminal`): only the very exec the timer was
    /// set for, on a stream that is still going on, is recovered.
    async fn exec_watchdog_fired(
        &mut self,
        exec_id: &str,
        message_id: u32,
        reason: &str,
    ) -> Result<(), String> {
        let exec_id = exec_id.trim();
        if exec_id.is_empty() {
            return Ok(());
        }
        let Some(pending) = self.runtime.bridges.execs.get(exec_id).cloned() else {
            return Ok(());
        };
        if pending.message_id != message_id {
            return Ok(());
        }
        let terminal = self
            .broker
            .with(&self.request_id, |s| s.status.is_terminal())
            .unwrap_or(true);
        if terminal || pending.kind.trim() == "shell" {
            // Shells answer to their own foreground recovery.
            return Ok(());
        }
        if pending.kind.trim() == "subagent" {
            // A native subagent is given one more timeout while the client
            // has not reported its end: it does not stream heartbeats, so
            // the watchdog cannot tell a slow subagent from a dead one (Go
            // `deferNativeSubagentExecWatchdog`). The running-state half of
            // the check is the delegation unit's.
            let deferrals = self
                .runtime
                .subagent_watchdog_deferrals
                .entry(exec_id.to_owned())
                .or_insert(0);
            if *deferrals < crate::exec_watchdog::NATIVE_SUBAGENT_WATCHDOG_MAX_DEFERRALS {
                *deferrals += 1;
                return Ok(());
            }
        }
        self.recover_exec_without_terminal(&pending, reason).await
    }

    /// An exec that never answered is answered for (Go
    /// `recoverExecWithoutTerminal`): the hidden write/patch kinds are
    /// recovered differently, with their own units.
    async fn recover_exec_without_terminal(
        &mut self,
        pending: &crate::bridge::PendingExec,
        reason: &str,
    ) -> Result<(), String> {
        if pending.kind.trim() == "subagent" {
            // The client still runs the subagent: it is told to stop before
            // the timeout is written, or it would keep going invisibly. The
            // delegation status update is the delegation unit's.
            self.publish(crate::events::exec_abort(pending.message_id))?;
        }
        self.runtime.bridges.exec_completed(
            &pending.exec_id,
            pending.message_id,
            std::time::Instant::now(),
        );
        let tool_name = tool_name_of_exec(pending.kind);
        let payload = crate::exec_watchdog::synthetic_payload(
            tool_name,
            pending.kind,
            &pending.exec_id,
            reason,
        );
        self.append_tool_result(
            &pending.tool_call_id,
            tool_name,
            &pending.arguments,
            &payload,
            &pending.reasoning_content,
            None,
        )?;
        let (conversation_id, turn_seq) = self.identity();
        if !conversation_id.trim().is_empty() {
            let entry = crate::cancel::metadata_entry(
                turn_seq,
                &self.request_id,
                "exec_watchdog_recovery",
                &serde_json::json!({
                    "tool_call_id": pending.tool_call_id,
                    "message_id": pending.message_id,
                    "exec_id": pending.exec_id,
                    "exec_kind": pending.kind.trim(),
                    "reason": reason.trim(),
                }),
            );
            self.store
                .append(&conversation_id, vec![entry])
                .map_err(|error| error.to_string())?;
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            None,
        ))?;
        self.request_checkpoint();
        self.reconcile();
        Ok(())
    }

    /// The watchdog of a turn that waits for the client went off (Go
    /// `handleTurnStaleTimeout`): nothing is wrong while the provider runs,
    /// work is handed out, or the user is being asked; stuck for the first
    /// time the turn is given grace, stuck for good it is completed by force.
    async fn turn_stale_fired(&mut self) -> Result<(), String> {
        let Some((status, phase, provider_active)) = self
            .broker
            .with(&self.request_id, |s| (s.status, s.phase, s.provider_active))
        else {
            return Ok(());
        };
        let turn = crate::watchdog::TurnState {
            phase,
            status,
            provider_active,
            delegation_active: self
                .runtime
                .bridges
                .execs
                .values()
                .any(|exec| crate::watchdog::is_turn_stale_protected(exec.kind)),
            awaiting_user: crate::watchdog::awaiting_user(
                self.runtime
                    .bridges
                    .interactions
                    .values()
                    .map(|interaction| interaction.kind.as_str()),
            ),
        };
        match self
            .runtime
            .watchdog
            .turn_stale(&turn, std::time::Instant::now())
        {
            crate::watchdog::TurnStale::Leave { .. } | crate::watchdog::TurnStale::EnterGrace => {
                // Rearming is the scheduler's; the grace is remembered inside
                // the watchdog.
                Ok(())
            }
            crate::watchdog::TurnStale::ForceComplete => self.force_complete_turn_stale().await,
        }
    }

    /// The turn waited through its grace and is still stuck (Go
    /// `forceCompleteTurnStale`): every ordinary pending exec is answered
    /// for; the long-running ones answer to their own watchdog, and with
    /// nothing pending at all the provider is asked again directly.
    async fn force_complete_turn_stale(&mut self) -> Result<(), String> {
        let pendings: Vec<crate::bridge::PendingExec> =
            self.runtime.bridges.execs.values().cloned().collect();
        let mut protected = 0usize;
        let mut recoverable = Vec::new();
        for pending in pendings {
            if crate::watchdog::is_turn_stale_protected(pending.kind) {
                protected += 1;
            } else {
                recoverable.push(pending);
            }
        }
        for pending in &recoverable {
            self.recover_exec_without_terminal(pending, "turn_stale_force_complete")
                .await?;
        }
        if protected > 0 {
            // Long-running work is progress: the turn is not stuck, and the
            // orphan cancel goes with it — both timers are the scheduler's.
            self.runtime.watchdog.left_waiting();
            return Ok(());
        }
        if recoverable.is_empty() {
            // Stuck with nothing pending: a sequence mismatch dropped every
            // real answer, so the completion that waits is dropped and the
            // provider is asked again.
            self.runtime.control.completion = None;
            self.runtime.control.request(ProviderAction::Resume);
        }
        self.reconcile();
        self.runtime.watchdog.left_waiting();
        Ok(())
    }

    /// A delegated batch the turn waits for ended (Go
    /// `handleDelegationResult`): its answer is the Task call's result, the
    /// client is shown the finished card — with the result carried, or the
    /// client would read the card as cancelled — and the turn goes on.
    /// Go `tryStartDelegatedTask`: a Task call in multitask mode starts a
    /// delegation aggregate instead of the native subagent instruction.
    /// `Ok(true)` means the aggregate owns the exec now; `Ok(false)` means
    /// nothing was delegated and the call takes the native path.
    ///
    /// Deliberate gaps of the service-layer wiring: the initial checkpoint
    /// publish with its immediate second one, the keepalive progress loop,
    /// and the long-running exec watchdog registration.
    fn try_start_delegated_task(
        &mut self,
        invocation: &crate::provider_event::ToolInvocation,
    ) -> Result<bool, String> {
        let Some(delegation) = &self.delegation else {
            return Ok(false);
        };
        let mode = self
            .broker
            .with(&self.request_id, |s| s.mode)
            .unwrap_or(cursor_proto::agent::v1::AgentMode::Agent);
        if mode != cursor_proto::agent::v1::AgentMode::Multitask {
            return Ok(false);
        }
        // A second dispatch of the same tool call does not start a second
        // aggregate (Go `errDelegationAggregateExists`).
        if self.runtime.bridges.execs.values().any(|exec| {
            exec.kind == "delegation_aggregate" && exec.tool_call_id == invocation.call_id
        }) {
            return Err("delegation aggregate already exists for tool call".into());
        }
        let (parent_model_id, parent_model_name) = self
            .broker
            .with(&self.request_id, |s| {
                let model_id = s.selected.model_id.clone();
                // Go `firstNonEmpty(stream.ModelName, stream.ModelID)`.
                let name = if s.selected.model_name.trim().is_empty() {
                    model_id.clone()
                } else {
                    s.selected.model_name.clone()
                };
                (model_id, name)
            })
            .unwrap_or_default();
        let exec_id = crate::delegation_dispatch::aggregate_exec_id();
        let base = crate::delegation_dispatch::build_worker_request(
            &invocation.args_json,
            &self.request_id,
            &exec_id,
            &parent_model_id,
            &parent_model_name,
        )?;
        let workers = crate::delegation_workers::enabled_worker_requests(&base, &delegation.config);
        if workers.is_empty() {
            return Ok(false);
        }
        let pass = &self.runtime.pass;
        let provider_pass = pass.pass_count as i64;
        let pending = crate::bridge::PendingExec {
            message_id: 0,
            exec_id: exec_id.clone(),
            tool_call_id: invocation.call_id.clone(),
            arguments: invocation.args_json.clone(),
            kind: "delegation_aggregate",
            opened_at: Some(std::time::SystemTime::now()),
            stdout: String::new(),
            stderr: String::new(),
            provider_pass: provider_pass as i32,
            model_call_id: pass.model_call_id.clone(),
            reasoning_content: pass.reasoning.clone(),
            reasoning_signature: pass.signature.clone(),
            reasoning_signature_source: pass.signature_source.clone(),
            stream_state: "opened".to_owned(),
        };
        let reference =
            crate::delegation_dispatch::exec_ref(&exec_id, &invocation.call_id, provider_pass);
        let sink = delegation.sink();
        let started =
            delegation
                .multitask
                .start(sink, reference, base, workers, delegation.config.clone());
        match started {
            Ok(true) => {
                self.runtime
                    .bridges
                    .execs
                    .insert(pending.exec_id.clone(), pending);
                delegation.mirror.register(&exec_id);
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn delegation_result(&mut self, result: DelegationResult) -> Result<(), String> {
        let exec_id = result.exec_id.trim();
        let pending = self.runtime.bridges.execs.get(exec_id).cloned();
        let Some(pending) = pending else {
            // An aggregate a follow-up cancel sent to the background answers
            // to the conversation, not the dead stream: that absorbing is
            // the follow-up-cancel unit's.
            return Ok(());
        };
        if pending.kind.trim() != "delegation_aggregate" || result.aggregate_id.trim() != exec_id {
            return Ok(());
        }
        let payload = match result.payload.trim() {
            "" => serde_json::json!({
                "aggregate_id": result.aggregate_id.trim(),
                "status": "failed",
                "error": "empty delegation result",
            })
            .to_string(),
            payload => payload.to_owned(),
        };
        self.runtime.bridges.exec_completed(
            &pending.exec_id,
            pending.message_id,
            std::time::Instant::now(),
        );
        if let Some(delegation) = &self.delegation {
            delegation.mirror.complete(exec_id);
        }
        // Go records the run's terminal state for the checkpoint's
        // subagent_runs here; that registry is the multitask unit's.
        self.append_tool_result(
            &pending.tool_call_id,
            "Task",
            &pending.arguments,
            &payload,
            &pending.reasoning_content,
            None,
        )?;
        let duration_ms = pending
            .opened_at
            .and_then(|opened| {
                std::time::SystemTime::now()
                    .duration_since(opened)
                    .ok()
                    .map(|elapsed| elapsed.as_millis() as u64)
            })
            .unwrap_or(0)
            .max(1);
        let call = crate::delegation_aggregate::completed_task_call(
            &pending.arguments,
            &payload,
            &crate::delegation_aggregate::subagent_id(&pending.tool_call_id),
            duration_ms,
        );
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            Some(call),
        ))?;
        // Forced, as with the other terminal external answers: the batch may
        // have outlived the client's attention.
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .run
            .push(crate::service_run_effects::RunRequest::PublishCheckpointForce);
        self.reconcile();
        Ok(())
    }

    /// A compaction ended, well or not (Go `handleCompactionEvent` for the
    /// compactions a model summarizes; the context-projection trigger is the
    /// projection unit's, and the pass lifecycle of the compaction itself —
    /// provider active, cancel — is the compaction runner's, neither of
    /// which exists yet).
    async fn compaction_event(&mut self, event: CompactionEvent) -> Result<(), String> {
        let Some((current_token, status)) = self
            .broker
            .with(&self.request_id, |s| (s.compaction_token, s.status))
        else {
            return Ok(());
        };
        if current_token != event.token {
            return Ok(());
        }
        // The compaction was the stream's provider work: its end clears that
        // side — the cancel is dropped, not called, the call being over —
        // and nothing waits to be asked of the provider any more.
        self.broker.with(&self.request_id, |s| {
            s.provider_active = false;
            s.provider_cancel = None;
        });
        self.runtime.control.action = ProviderAction::None;
        if status.is_terminal() {
            return Ok(());
        }
        let Some(plan) = event.plan.clone() else {
            if event.error.is_none() {
                return Err("pending compaction plan is missing".to_owned());
            }
            // A failure without its plan is still written and ends the turn.
            return self.compaction_failed(None, event.error.as_deref().unwrap_or_default());
        };
        if plan.trigger.trim() == crate::compaction_summary::PROJECTION_TRIGGER {
            // The quiet maintenance summary has its own completion paths,
            // ported with the projection chain.
            return Ok(());
        }
        if let Some(error) = event.error.as_deref() {
            return self.compaction_failed(Some(&plan), error);
        }
        self.apply_compaction(&plan, &event.summary_text).await
    }

    /// The compaction could not be written: its failure is recorded and the
    /// turn ends with it (Go `handleCompactionEvent`'s error half).
    fn compaction_failed(
        &mut self,
        plan: Option<&crate::compaction_entries::Plan>,
        error: &str,
    ) -> Result<(), String> {
        let (conversation_id, _turn_seq) = self.identity();
        if !conversation_id.trim().is_empty() {
            let entry = crate::compaction_entries::failed_entry(plan, Some(error));
            self.store
                .append(&conversation_id, vec![entry])
                .map_err(|error| error.to_string())?;
        }
        self.broker
            .set_phase(&self.request_id, crate::broker::Phase::Failed);
        self.broker
            .fail(&self.request_id, "unknown", error)
            .map_err(|error| error.to_string())
    }

    /// A good summary replaces the compacted history, is published, and the
    /// turn goes on — or ends, when the compaction was asked for by hand (Go
    /// `applyCompactionPlan` and the success half of `handleCompactionEvent`).
    async fn apply_compaction(
        &mut self,
        plan: &crate::compaction_entries::Plan,
        summary_text: &str,
    ) -> Result<(), String> {
        use crate::delegated_prepare::Compiler as _;

        let (conversation_id, turn_seq) = self.identity();
        if conversation_id.trim().is_empty() {
            return Ok(());
        }
        // The candidate is compacted and its cost validated before anything
        // is written: a compaction that still does not fit changes nothing
        // and ends the turn instead.
        let mut candidate = self
            .store
            .load(&conversation_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("conversation not found: {conversation_id}"))?;
        crate::compaction_entries::apply(&mut candidate, plan, summary_text, None);
        let (mode, model_name, latest_user_text) = self
            .broker
            .with(&self.request_id, |s| {
                (
                    s.mode,
                    s.selected.model_name.clone(),
                    s.latest_user_text.clone(),
                )
            })
            .unwrap_or((
                cursor_proto::agent::v1::AgentMode::Agent,
                String::new(),
                String::new(),
            ));
        let latest_user_text = if plan.preserve_current_turn_inputs {
            plan.current_user_text.clone()
        } else {
            latest_user_text
        };
        let compiled = self
            .compiler
            .compile(&candidate, mode, &latest_user_text, &model_name)
            .map_err(|error| error.to_string())?;
        let messages = crate::delegated_prepare::guard_compiled(compiled.messages);
        let estimated = crate::compaction::estimate_prompt_tokens(&messages, &compiled.tools);
        if let Err(error) = crate::compaction_entries::validate_candidate_budget(estimated, plan) {
            return self.compaction_failed(Some(plan), &error.message);
        }
        let replacement = candidate.entries.clone();
        self.store
            .replace_entries(&conversation_id, replacement, |conversation| {
                conversation.token_details_used_tokens = 0;
                conversation.usage_anchor_tokens = 0;
                conversation.usage_anchor_message_count = 0;
                conversation.auto_compaction_pending = false;
                conversation.auto_compaction_prompt_tokens = 0;
                conversation.auto_compaction_reserve_tokens = 0;
                conversation.auto_compaction_triggered_at = String::new();
                conversation.auto_compaction_source_model_call_id = String::new();
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        // The carry-forward of the summary collapses to nothing: the store
        // here is the single record Go copies back into.
        self.publish(crate::events::summary(summary_text))?;
        self.request_checkpoint();
        // `publishSummaryCompleted`: the thought is annotated in the history
        // before the client is told.
        let thought = match plan.hook_message.trim() {
            "" => "Conversation context compacted.",
            hook => hook,
        };
        let annotation = crate::cancel::metadata_entry(
            turn_seq,
            &self.request_id,
            "thought_annotation",
            &serde_json::json!({
                "kind": "summary_completed",
                "thought": thought,
            }),
        );
        self.store
            .append(&conversation_id, vec![annotation])
            .map_err(|error| error.to_string())?;
        self.publish(crate::events::summary_completed(&self.request_id))?;
        if plan.trigger.trim() == "manual" {
            // A compaction asked for by hand is the whole turn: it ends
            // completed, and the conversation's owner is released — the
            // queue that is the service layer's.
            self.publish(crate::events::turn_ended(0, 0, 0, 0))?;
            self.broker
                .complete(&self.request_id, "", "")
                .map_err(|error| error.to_string())?;
            self.broker
                .set_phase(&self.request_id, crate::broker::Phase::Completed);
            return Ok(());
        }
        self.runtime.control.request(ProviderAction::Resume);
        self.reconcile();
        Ok(())
    }

    /// What a cancel does, by the intent it came with (Go
    /// `handleCancelIntent`); the timer of a stream whose client left ends
    /// in the same handling.
    fn cancel_intent(
        &mut self,
        intent: &crate::service_cancel::CancelIntent,
    ) -> Result<(), String> {
        let conversation_id = self
            .broker
            .with(&self.request_id, |s| s.conversation_id.clone())
            .unwrap_or_default();
        // Go `CancelStream` asks after the delegation aggregates before the
        // pending execs are answered and forgotten: after `handle_cancel`
        // the bridges hold nothing to scan.
        let aggregates: Vec<String> = self
            .runtime
            .bridges
            .execs
            .values()
            .filter(|exec| exec.kind == "delegation_aggregate")
            .map(|exec| exec.exec_id.clone())
            .collect();
        let mut effects = StreamCancel {
            store: &self.store,
            conversation_id: &conversation_id,
            bridges: &mut self.runtime.bridges,
            checkpoint_initialized: self.checkpoint_initialized,
            outbox: Vec::new(),
        };
        let result = handle_cancel(&self.broker, &mut effects, intent);
        let outbox = std::mem::take(&mut effects.outbox);
        let left = deliver(&self.broker, &self.request_id, outbox);
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outbound
            .extend(left);
        // A cancel lands on every delegation aggregate the stream still
        // runs. The latch is provider-pass aware — a startup of the pass
        // being canceled does not survive it.
        if result.is_ok()
            && let Some(delegation) = &self.delegation
        {
            let provider_pass = self.runtime.pass.pass_count as i64;
            delegation.mirror.latch_startup_cancel(provider_pass);
            for aggregate_id in aggregates {
                delegation.multitask.cancel_aggregate(&aggregate_id);
            }
        }
        result
    }

    /// A one-shot exec acked with a close before its result, and the wait
    /// for the result is over (Go `streamTimerNonStreamingRecovery` and
    /// `recoverNonStreamingExecAfterStreamClose`): only the very exec whose
    /// transport is still closed is answered for.
    async fn non_streaming_recovery_fired(
        &mut self,
        exec_id: &str,
        message_id: u32,
    ) -> Result<(), String> {
        let Some(pending) = self.runtime.bridges.execs.get(exec_id.trim()).cloned() else {
            return Ok(());
        };
        if pending.message_id != message_id || pending.stream_state.trim() != "transport_closed" {
            return Ok(());
        }
        self.runtime.bridges.exec_completed(
            &pending.exec_id,
            pending.message_id,
            std::time::Instant::now(),
        );
        let tool_name = tool_name_of_exec(pending.kind);
        // The git_diff fallback is the watchdog's: the model must not take a
        // closed transport for a clean tree, whichever recovery fired.
        let payload = if pending.kind.trim() == "git_diff" {
            crate::exec_watchdog::synthetic_payload(
                tool_name,
                pending.kind,
                &pending.exec_id,
                crate::exec_watchdog::GIT_DIFF_TRANSPORT_CLOSED_REASON,
            )
        } else {
            format!("{tool_name} transport closed before terminal result arrived")
        };
        self.append_tool_result(
            &pending.tool_call_id,
            tool_name,
            &pending.arguments,
            &payload,
            &pending.reasoning_content,
            None,
        )?;
        let (conversation_id, turn_seq) = self.identity();
        if !conversation_id.trim().is_empty() {
            let entry = crate::cancel::metadata_entry(
                turn_seq,
                &self.request_id,
                "tool_transport_closed",
                &serde_json::json!({
                    "tool_call_id": pending.tool_call_id,
                    "message_id": pending.message_id,
                    "exec_id": pending.exec_id,
                    "exec_kind": pending.kind.trim(),
                    "payload": payload,
                }),
            );
            self.store
                .append(&conversation_id, vec![entry])
                .map_err(|error| error.to_string())?;
        }
        self.publish(crate::events::tool_call_completed(
            &pending.tool_call_id,
            &pending.model_call_id,
            None,
        ))?;
        // Forced, where the other recoveries publish a plain one: the close
        // is itself a sign the client may not be reading any more (Go
        // `publishCheckpointForce`).
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .run
            .push(crate::service_run_effects::RunRequest::PublishCheckpointForce);
        self.reconcile();
        Ok(())
    }

    /// The timer of a stream whose client may be gone went off (Go
    /// `streamTimerOrphanCancel`). Work that is still going on is given time
    /// for the client to come back — the rearming is the scheduler's, the
    /// counting the watchdog's — but not for ever: a stream that is given up
    /// on ends interrupted, not canceled, for a canceled turn is taken back
    /// out of what the model saw.
    async fn orphan_cancel_fired(&mut self, reason: &str) -> Result<(), String> {
        let Some((status, provider_active, subscribers)) =
            self.broker.with(&self.request_id, |s| {
                (s.status, s.provider_active, s.subscriber_count())
            })
        else {
            return Ok(());
        };
        let state = crate::watchdog::OrphanState {
            subscribers,
            status,
            provider_active,
            pending_work: self.runtime.bridges.count(),
            delegation_active: self
                .runtime
                .bridges
                .execs
                .values()
                .any(|exec| crate::watchdog::is_turn_stale_protected(exec.kind)),
        };
        // Go's `hasActiveDelegation` also asks the native delegation runtime,
        // which is the delegation unit's; the protected exec kinds cover what
        // exists so far.
        match self.runtime.watchdog.orphan_cancel(&state) {
            crate::watchdog::OrphanCancel::Ignore | crate::watchdog::OrphanCancel::Defer { .. } => {
                Ok(())
            }
            crate::watchdog::OrphanCancel::Cancel => {
                let reason = match reason.trim() {
                    "" => "[canceled] RunSSE client disconnected",
                    reason => reason,
                };
                self.cancel_intent(&crate::service_cancel::CancelIntent {
                    request_id: self.request_id.clone(),
                    reason: reason.to_owned(),
                    terminal_status: String::new(),
                })
            }
            crate::watchdog::OrphanCancel::GiveUp { .. } => {
                let result = self.cancel_intent(&crate::service_cancel::CancelIntent {
                    request_id: self.request_id.clone(),
                    reason: "[interrupted] RunSSE client stayed disconnected".to_owned(),
                    terminal_status: crate::service_cancel::CONVERSATION_STATUS_INTERRUPTED
                        .to_owned(),
                });
                // The cancel writes the history only with the checkpoint
                // initialized; the disk state must leave running either way
                // (Go `forceMarkConversationInterrupted`).
                let conversation_id = self
                    .broker
                    .with(&self.request_id, |s| s.conversation_id.clone())
                    .unwrap_or_default();
                if !conversation_id.trim().is_empty() {
                    let _ = self
                        .store
                        .append_if(&conversation_id, false, |conversation| {
                            crate::interrupted::interrupt_entries(
                                conversation,
                                false,
                                crate::history::Timestamp::default(),
                                "RunSSE client stayed disconnected",
                            )
                        });
                }
                // The checkpoint-cancel path waits for the client to confirm
                // the blobs — the very thing a client that left never does —
                // so the stream is forced terminal (Go
                // `terminalizeOrphanedStream`).
                let active = self
                    .broker
                    .with(&self.request_id, |s| !s.status.is_terminal())
                    .unwrap_or(false);
                if active {
                    self.broker.stop_provider(&self.request_id);
                    let _ = self.broker.cancel(
                        &self.request_id,
                        "[interrupted] RunSSE client stayed disconnected",
                    );
                    self.broker
                        .set_phase(&self.request_id, crate::broker::Phase::Canceled);
                }
                result
            }
        }
    }
}
