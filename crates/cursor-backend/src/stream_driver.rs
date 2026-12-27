//! The driver that carries out what a stream's actor asks for (Go
//! `service_turn.go`, `service_provider.go` and the checkpoint half of
//! `blob_sync.go`): checkpoints and their blobs, provider passes, usage and
//! turn completion. The actor keeps the turn's order; this does the work that
//! touches the store, the provider and the client stream.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Instant, SystemTime};

use prost::Message as _;
use rand::RngCore as _;
use sha2::{Digest as _, Sha256};

use crate::actor::{Actor, PostError};
use crate::broker::{Broker, Event, Failure, Phase};
use crate::cancel::metadata_entry;
use crate::checkpoint::{Answer, BlobCache, BlobSync, TerminalAction, Timeout};
use crate::checkpoint_projection::{self, CheckpointProjection};
use crate::compaction::{self, UsageAnchor};
use crate::delegated_prepare::{Compiler, guard_compiled};
use crate::done_effects::DoneOutbound;
use crate::events;
use crate::history::{ConversationFile, ConversationFileStore, ProviderCall, Timestamp};
use crate::model::types::StreamRequest;
use crate::output_budget;
use crate::prompt_compile::DefaultCompiler;
use crate::provider_event::ProviderEvent;
use crate::recovery::COMPACTION_AUTO_RESERVE_TOKENS;
use crate::runtime_summary::build_turn_summary_text;
use crate::service_cancel_effects::Outbound;
use crate::service_run_effects::RunRequest;
use crate::stream_handler::{
    BeginProviderPass, DoneRequest, ProviderFailure, ProviderPass, Requests, StreamCommand,
};
use crate::token_breakdown::checkpoint_breakdown;
use crate::token_usage::{self, TokenStateUpdate, TurnUsage, clamp_to_u32, turn_event_id};
use crate::turn::PendingCompletion;
use crate::turn_completion::{completed_entry, finish_after_checkpoint};
use crate::turn_failure::CONTEXT_OVERFLOW_MESSAGE;
use crate::usage_store::{Event as UsageEvent, KIND_TURN, UsageStore};

const OUTPUT_TRUNCATED_CODE: &str = "output_truncated";
const OUTPUT_TRUNCATED_TEXT: &str =
    "模型输出达到 token 上限，已保留部分回复；请继续或缩短请求后重试。";

/// How the driver resolves what the service configuration does not yet know.
pub struct DriverConfig {
    pub compiler: DefaultCompiler,
    /// The window used while channel resolution is not wired in.
    pub context_window_tokens: i64,
    pub configured_max_tokens: i64,
    pub configured_from_channel: bool,
    /// The build profile decides whether per-turn summary events are sent.
    pub has_grok_build_profile: bool,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            compiler: DefaultCompiler {
                today: String::new(),
                sections: Default::default(),
            },
            context_window_tokens: token_usage::DEFAULT_RESOLVED_CONTEXT_WINDOW_TOKENS,
            configured_max_tokens: 0,
            configured_from_channel: false,
            has_grok_build_profile: false,
        }
    }
}

/// What a launcher does with a prepared provider pass.
pub trait ProviderLauncher: Send + Sync + 'static {
    fn start(&self, start: ProviderStart);
}

impl<T: ProviderLauncher + ?Sized> ProviderLauncher for Arc<T> {
    fn start(&self, start: ProviderStart) {
        (**self).start(start)
    }
}

/// 只保留统计展示所需的渠道信息，不保留密钥、请求头及可能带凭证的路径或参数。
struct ChannelInfo {
    model: String,
    provider: String,
    group_name: String,
    origin: String,
    started: Instant,
    first_event_ms: i64,
}

/// A provider pass ready to run. `stream_request` is the provider-neutral
/// request; the flat fields are the facts the driver and tests most often
/// need. `emit` and `done` post back to the stream actor with this pass's
/// token, so a stale pass cannot write into the turn.
pub struct ProviderStart {
    pub token: u64,
    pub model_call_id: String,
    pub pass_count: u32,
    pub request_id: String,
    pub conversation_id: String,
    pub model_id: String,
    pub model_name: String,
    pub max_tokens: i64,
    pub estimated_prompt_tokens: i64,
    pub prompt_anchor_message_count: i64,
    pub stream_request: StreamRequest,
    actor: Actor<StreamCommand, String>,
    channel: Arc<OnceLock<ChannelInfo>>,
    wake_driver: Option<tokio::sync::mpsc::Sender<()>>,
}

impl Clone for ProviderStart {
    fn clone(&self) -> Self {
        Self {
            token: self.token,
            model_call_id: self.model_call_id.clone(),
            pass_count: self.pass_count,
            request_id: self.request_id.clone(),
            conversation_id: self.conversation_id.clone(),
            model_id: self.model_id.clone(),
            model_name: self.model_name.clone(),
            max_tokens: self.max_tokens,
            estimated_prompt_tokens: self.estimated_prompt_tokens,
            prompt_anchor_message_count: self.prompt_anchor_message_count,
            stream_request: self.stream_request.clone(),
            actor: self.actor.clone(),
            channel: Arc::clone(&self.channel),
            wake_driver: self.wake_driver.clone(),
        }
    }
}

impl ProviderStart {
    pub(crate) fn note_channel(
        &self,
        channel: &crate::model::channel::ResolvedChannel,
        started: Instant,
    ) {
        self.channel.get_or_init(|| ChannelInfo {
            model: channel.model.clone(),
            provider: channel.provider.clone(),
            group_name: channel.group_name.clone(),
            origin: url::Url::parse(&channel.base_url)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default(),
            started,
            first_event_ms: started.elapsed().as_millis() as i64,
        });
    }

    fn wake(&self) {
        // 通知只代表有待处理工作，具体内容和顺序由请求队列保留。
        if let Some(tx) = &self.wake_driver {
            let _ = tx.try_send(());
        }
    }

    /// Tells the actor of an event and waits until it has been taken in:
    /// the provider is outside the actor, so nothing it waits for can be
    /// the actor itself, and the wait keeps the events in order.
    pub async fn emit(&self, event: ProviderEvent) -> Result<(), crate::actor::Interrupted> {
        let needs_driver = matches!(
            event,
            ProviderEvent::ToolInvocation(_)
                | ProviderEvent::ProviderError(_)
                | ProviderEvent::ContextWindowExceeded
        );
        self.actor
            .post_wait(StreamCommand::Provider {
                token: self.token,
                event,
            })
            .await
            .map_err(|_| crate::actor::Interrupted)?;
        if needs_driver {
            self.wake();
        }
        Ok(())
    }

    /// Tells the actor the pass ended and waits until it has been taken in,
    /// so that a drain started afterwards sees what the end asked for.
    pub async fn done(&self, awaiting_user: bool) -> Result<(), PostError<String>> {
        self.actor
            .post_wait(StreamCommand::ProviderDone {
                token: self.token,
                model_call_id: self.model_call_id.clone(),
                awaiting_user,
            })
            .await?;
        self.wake();
        Ok(())
    }
}

struct PreparedPass {
    request: StreamRequest,
    model_name: String,
    max_tokens: i64,
    estimated_prompt_tokens: i64,
    anchor_count: i64,
}

#[derive(Clone, Default)]
struct PassMeta {
    estimated_prompt_tokens: i64,
    anchor_count: i64,
    channel: Arc<OnceLock<ChannelInfo>>,
}

#[derive(Default)]
struct DriverState {
    blob_sync: BlobSync<cursor_proto::agent::v1::ConversationStateStructure>,
    blob_cache: BlobCache,
    output_floor: i64,
    prepared: HashMap<String, PreparedPass>,
    passes: HashMap<String, PassMeta>,
    summary_emitted_turn: i64,
    last_checkpoint_hash: String,
    last_checkpoint_sent: bool,
}

/// The consumer of one stream actor's request queues.
pub struct StreamDriver<L> {
    request_id: String,
    store: Arc<ConversationFileStore>,
    usage: Arc<UsageStore>,
    broker: Broker,
    launcher: L,
    config: DriverConfig,
    state: Mutex<DriverState>,
    wake_driver: Option<tokio::sync::mpsc::Sender<()>>,
    draining: tokio::sync::Mutex<()>,
}

impl<L: ProviderLauncher> StreamDriver<L> {
    pub fn new(
        request_id: impl Into<String>,
        store: Arc<ConversationFileStore>,
        usage: Arc<UsageStore>,
        broker: Broker,
        launcher: L,
        config: DriverConfig,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            store,
            usage,
            broker,
            launcher,
            config,
            state: Mutex::new(DriverState::default()),
            wake_driver: None,
            draining: tokio::sync::Mutex::new(()),
        }
    }

    /// 客户端等待回复时不会继续发消息，渠道结束后需要独立消费队列并等待检查点确认。
    pub(crate) fn start_live(
        mut self,
        actor: Actor<StreamCommand, String>,
        requests: Arc<Mutex<Requests>>,
    ) -> Arc<Self> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        self.wake_driver = Some(tx);
        let driver = Arc::new(self);
        let weak = Arc::downgrade(&driver);
        tokio::spawn(async move {
            let mut timed_revision = None;
            while rx.recv().await.is_some() {
                let Some(driver) = weak.upgrade() else { break };
                if driver.drain(&actor, &requests).await.is_err() {
                    let _ = driver
                        .broker
                        .fail(&driver.request_id, "internal", "处理模型回复失败");
                    break;
                }
                if let Some(revision) = driver.pending_terminal_revision()
                    && timed_revision != Some(revision)
                {
                    timed_revision = Some(revision);
                    let weak = weak.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(crate::checkpoint::BLOB_WRITE_TIMEOUT).await;
                        if let Some(driver) = weak.upgrade() {
                            let _guard = driver.draining.lock().await;
                            if driver.pending_terminal_revision() == Some(revision) {
                                let _ = driver.checkpoint_blobs_timed_out();
                            }
                        }
                    });
                }
            }
        });
        driver
    }

    fn pending_terminal_revision(&self) -> Option<u64> {
        self.state()
            .blob_sync
            .pending()
            .filter(|item| !item.terminal.is_none())
            .map(|item| item.revision)
    }

    pub fn usage(&self) -> &Arc<UsageStore> {
        &self.usage
    }

    fn state(&self) -> MutexGuard<'_, DriverState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, message: cursor_proto::agent::v1::AgentServerMessage) -> Result<(), String> {
        self.broker
            .publish(
                &self.request_id,
                Event {
                    message: Some(message),
                    ..Event::default()
                },
            )
            .map_err(|error| error.to_string())
    }

    /// Takes every request the actor has queued until none are left. Requests
    /// a consumer asks the actor for (notably a provider pass) are picked up
    /// by the next round of the same drain.
    pub async fn drain(
        &self,
        actor: &Actor<StreamCommand, String>,
        requests: &Arc<Mutex<Requests>>,
    ) -> Result<(), String> {
        // 客户端追加请求和渠道回调可能同时到达，同一轮只允许一个队列消费者。
        let _guard = self.draining.lock().await;
        loop {
            let (run, done, provider, outbound, drive_provider, complete, failure) = {
                let mut requests = requests.lock().unwrap_or_else(|e| e.into_inner());
                (
                    std::mem::take(&mut requests.run),
                    std::mem::take(&mut requests.done),
                    std::mem::take(&mut requests.provider),
                    std::mem::take(&mut requests.outbound),
                    std::mem::take(&mut requests.drive_provider),
                    std::mem::take(&mut requests.complete),
                    requests.provider_failure.take(),
                )
            };
            if let Some(failure) = failure {
                let ProviderFailure::Upstream(completion) = failure else {
                    return self.fail_context_window();
                };
                self.record_provider_usage(&completion, "provider_error", "")?;
                self.record_turn_finalized(&completion, "failed")?;
                return self
                    .broker
                    .fail(
                        &self.request_id,
                        "unavailable",
                        "模型渠道请求失败，请在助手中测试所选渠道并检查配置",
                    )
                    .map_err(|error| error.to_string());
            }
            if run.is_empty()
                && done.is_empty()
                && provider.is_empty()
                && outbound.is_empty()
                && !drive_provider
                && complete.is_empty()
            {
                return Ok(());
            }
            for request in run {
                self.consume_run(actor, request).await?;
            }
            for request in &done {
                self.consume_done(actor, request).await?;
            }
            for request in outbound {
                self.consume_outbound(request)?;
            }
            // A turn everything was answered for goes on as Go
            // `reconcileStream` has it: the completion first, were one
            // remembered, else another pass.
            for completion in &complete {
                self.complete_turn(completion)?;
            }
            if drive_provider && complete.is_empty() {
                self.prepare_provider(actor).await?;
            }
            for pass in provider {
                self.consume_provider_pass(pass, actor);
            }
        }
    }

    async fn consume_run(
        &self,
        actor: &Actor<StreamCommand, String>,
        request: RunRequest,
    ) -> Result<(), String> {
        match request {
            RunRequest::ReplaceCheckpoint => self.replace_checkpoint(),
            RunRequest::CheckpointBlobsTimedOut => self.checkpoint_blobs_timed_out(),
            RunRequest::PublishCheckpoint => self.publish_checkpoint(false, TerminalAction::None),
            RunRequest::PublishCheckpointForce => {
                self.publish_checkpoint(true, TerminalAction::None)
            }
            RunRequest::StartProvider => self.prepare_provider(actor).await.map(|_| ()),
        }
    }

    fn replace_checkpoint(&self) -> Result<(), String> {
        let conversation_id = self.conversation_id()?;
        if self
            .store
            .load(&conversation_id)
            .map_err(|error| error.to_string())?
            .is_none()
        {
            return Err("checkpoint conversation is required".into());
        }
        Ok(())
    }

    async fn consume_done(
        &self,
        actor: &Actor<StreamCommand, String>,
        done: &DoneRequest,
    ) -> Result<(), String> {
        // Go records the provider call, the token state, the summary carry
        // and the per-turn summary for every well-ended pass before deciding
        // what its end means for the turn.
        self.record_provider_usage(&done.completion, "completed", "")?;
        self.update_token_state(&done.completion, true)?;
        self.sync_summary(&done.completion)?;
        self.emit_turn_summary(&done.completion);
        if let Err(cause) = &done.handled {
            return self.fail_stream("unknown", cause);
        }
        if let Some((code, cause)) = &done.failure {
            return self.fail_stream(code, cause);
        }
        for outbound in &done.outbound {
            match outbound {
                DoneOutbound::SyncSummary => self.sync_summary(&done.completion)?,
                DoneOutbound::PublishCheckpoint => {
                    self.publish_checkpoint(false, TerminalAction::None)?;
                }
                DoneOutbound::RequestResume => {
                    // The actor already asked its control state for the resume;
                    // DriveProvider is the request for the driver when it wins.
                }
                DoneOutbound::DriveProvider => {
                    self.prepare_provider(actor).await?;
                }
                DoneOutbound::RaiseOutputFloor(floor) => {
                    self.state().output_floor = *floor;
                }
                DoneOutbound::CompleteTurn(completion) => {
                    self.complete_turn(completion)?;
                }
                DoneOutbound::FailTruncated(completion) => {
                    self.fail_truncated(completion, &done.finish_reason)?;
                }
            }
        }
        Ok(())
    }

    fn consume_outbound(&self, outbound: Outbound) -> Result<(), String> {
        match outbound {
            Outbound::CheckpointCancel { message } => {
                self.publish_checkpoint(true, TerminalAction::cancellation(&message))
            }
            Outbound::FlushCheckpoint => {
                // Rust history writes are synchronous for now. The debounced
                // checkpoint-persist port will make this a real flush.
                Ok(())
            }
            Outbound::DrainRunQueue
            | Outbound::BackgroundFollowUpDelegations
            | Outbound::CancelStreamDelegations
            | Outbound::CloseInteractions { .. }
            | Outbound::CancelSubagent { .. }
            | Outbound::ExecAbort { .. }
            | Outbound::TurnEnded => Ok(()),
        }
    }

    fn conversation_id(&self) -> Result<String, String> {
        self.broker
            .with(&self.request_id, |s| s.conversation_id.clone())
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| format!("request is not active: {}", self.request_id))
    }

    fn load_conversation(&self) -> Result<ConversationFile, String> {
        let conversation_id = self.conversation_id()?;
        self.store
            .load(&conversation_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "checkpoint conversation is not initialized".into())
    }

    fn model_call_id() -> String {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15]
        )
    }

    async fn prepare_provider(&self, actor: &Actor<StreamCommand, String>) -> Result<bool, String> {
        let Some((
            status,
            active,
            conversation_id,
            model_id,
            model_name,
            thinking,
            requested_window,
            mode,
            latest_user_text,
        )) = self.broker.with(&self.request_id, |s| {
            (
                s.status,
                s.provider_active,
                s.conversation_id.clone(),
                s.selected.model_id.clone(),
                s.selected.model_name.clone(),
                s.selected.thinking_effort.clone(),
                s.selected.context_window_tokens,
                s.mode,
                s.latest_user_text.clone(),
            )
        })
        else {
            return Ok(false);
        };
        if status.is_terminal() || active {
            return Ok(false);
        }
        let conversation = self.load_conversation()?;
        let compiled =
            self.config
                .compiler
                .compile(&conversation, mode, &latest_user_text, &model_name)?;
        let messages = guard_compiled(compiled.messages);
        let tools = compiled.tools;
        let anchor = UsageAnchor {
            tokens: conversation.usage_anchor_tokens,
            message_count: conversation.usage_anchor_message_count,
        };
        let estimated =
            compaction::estimate_prompt_tokens_anchored(Some(anchor), &messages, &tools);
        let context_window = if conversation.token_details_max_tokens > 0 {
            i64::from(conversation.token_details_max_tokens)
        } else {
            self.config.context_window_tokens
        };
        let recovery_floor = self.state().output_floor;
        let budget = output_budget::resolve(&output_budget::Input {
            model_id: &model_id,
            model_name: &model_name,
            configured_max_tokens: self.config.configured_max_tokens,
            configured_from_channel: self.config.configured_from_channel,
            context_window,
            estimated_prompt_tokens: estimated,
            thinking_effort: &thinking,
            recovery_floor,
        });
        let max_tokens = budget.max_tokens;
        if output_budget::validate_request(context_window, estimated, max_tokens).is_err() {
            self.fail_context_window()?;
            return Ok(false);
        }
        let model_call_id = Self::model_call_id();
        let anchor_count = messages.len() as i64;
        let request = StreamRequest {
            model_call_id: model_call_id.clone(),
            model_id: model_id.clone(),
            provider_model_id: String::new(),
            reasoning_effort: thinking.clone(),
            max_tokens,
            thinking_effort: thinking.clone(),
            anthropic_thinking_effort: thinking,
            anthropic_max_tokens: max_tokens,
            conversation_id: conversation_id.clone(),
            stable_message_count: compiled.stable_message_count as i64,
            messages,
            context_window_tokens: context_window,
            resolved_context_window_tokens: context_window,
            requested_context_window_tokens: i64::from(requested_window),
            output_safety_tokens: crate::recovery::OUTPUT_SAFETY_TOKENS,
            tools,
            ..StreamRequest::default()
        };
        self.state().prepared.insert(
            model_call_id.clone(),
            PreparedPass {
                request,
                model_name,
                max_tokens,
                estimated_prompt_tokens: estimated,
                anchor_count,
            },
        );
        actor
            .post_wait(StreamCommand::BeginProviderPass(Box::new(
                BeginProviderPass {
                    model_call_id,
                    request_max_tokens: max_tokens,
                    estimated_prompt_tokens: estimated,
                },
            )))
            .await
            .map_err(|error| match error {
                PostError::Failed(error) => error,
                PostError::Interrupted => "provider loop interrupted".into(),
            })?;
        Ok(true)
    }

    fn consume_provider_pass(&self, pass: ProviderPass, actor: &Actor<StreamCommand, String>) {
        let Some(prepared) = self.state().prepared.remove(&pass.model_call_id) else {
            return;
        };
        let channel = Arc::new(OnceLock::new());
        self.state().passes.insert(
            pass.model_call_id.clone(),
            PassMeta {
                estimated_prompt_tokens: prepared.estimated_prompt_tokens,
                anchor_count: prepared.anchor_count,
                channel: Arc::clone(&channel),
            },
        );
        self.launcher.start(ProviderStart {
            token: pass.token,
            model_call_id: pass.model_call_id.clone(),
            pass_count: pass.pass_count,
            request_id: self.request_id.clone(),
            conversation_id: prepared.request.conversation_id.clone(),
            model_id: prepared.request.model_id.clone(),
            model_name: prepared.model_name.clone(),
            max_tokens: prepared.max_tokens,
            estimated_prompt_tokens: prepared.estimated_prompt_tokens,
            prompt_anchor_message_count: prepared.anchor_count,
            stream_request: prepared.request,
            actor: actor.clone(),
            channel,
            wake_driver: self.wake_driver.clone(),
        });
    }

    fn pass_meta(&self, model_call_id: &str) -> PassMeta {
        self.state()
            .passes
            .get(model_call_id)
            .cloned()
            .unwrap_or_default()
    }

    fn turn_usage(&self, completion: &PendingCompletion) -> TurnUsage {
        let usage = &completion.usage;
        let model = self
            .broker
            .with(&self.request_id, |s| {
                let selected = &s.selected;
                if selected.model_name.trim().is_empty() {
                    selected.model_id.clone()
                } else {
                    selected.model_name.clone()
                }
            })
            .unwrap_or_default();
        TurnUsage {
            model: model.clone(),
            logical_model: model.clone(),
            provider_model: model,
            role: "parent".into(),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            usage_present: usage.usage_present,
            cache_read_present: usage.cache_read_present,
            cache_write_present: usage.cache_write_present,
            ..TurnUsage::default()
        }
    }

    fn record_provider_usage(
        &self,
        completion: &PendingCompletion,
        status: &str,
        error_text: &str,
    ) -> Result<(), String> {
        if completion.request_id.trim().is_empty() {
            return Ok(());
        }
        let usage = self.turn_usage(completion);
        let Some(mut event) = token_usage::standalone_event(
            &completion.request_id,
            &completion.model_call_id,
            status,
            &usage,
            error_text,
            Timestamp::now(),
        ) else {
            return Ok(());
        };
        if status.trim() == "provider_error" && event.error_code.trim().is_empty() {
            event.error_code = "provider_error".into();
        }
        if let Some(info) = self.pass_meta(&completion.model_call_id).channel.get() {
            if !info.model.is_empty() {
                event.model.clone_from(&info.model);
                event.provider_model.clone_from(&info.model);
            }
            event.provider.clone_from(&info.provider);
            event.group_name.clone_from(&info.group_name);
            event.base_url.clone_from(&info.origin);
            event.ttft_ms = info.first_event_ms;
            event.duration_ms = info.started.elapsed().as_millis() as i64;
        }
        self.usage.upsert_event(event.clone())?;
        if completion.conversation_id.trim().is_empty() {
            return Ok(());
        }
        self.store
            .update_meta(&completion.conversation_id, |conversation| {
                conversation.last_provider_call = Some(ProviderCall {
                    request_id: completion.request_id.trim().into(),
                    model_call_id: completion.model_call_id.trim().into(),
                    provider: event.provider.clone(),
                    model: event.model.clone(),
                    status: status.trim().into(),
                    error_text: error_text.trim().into(),
                    degraded: event.degraded.clone(),
                    updated_at: Timestamp::now(),
                });
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn update_token_state(
        &self,
        completion: &PendingCompletion,
        finalize_auto_compaction: bool,
    ) -> Result<(), String> {
        let meta = self.pass_meta(&completion.model_call_id);
        let mut usage = self.turn_usage(completion);
        // A provider that did not report input usage leaves the pre-request
        // estimate as what the prompt cost; it is no anchor.
        let mut estimated = false;
        if usage.prompt_tokens_total() == 0 && meta.estimated_prompt_tokens > 0 {
            usage.input_tokens = meta.estimated_prompt_tokens;
            estimated = true;
        }
        if !usage.has_any() || completion.conversation_id.trim().is_empty() {
            return Ok(());
        }
        let mut update = TokenStateUpdate {
            usage: &usage,
            anchor_count: if estimated { 0 } else { meta.anchor_count },
            context_window_tokens: clamp_to_u32(self.config.context_window_tokens),
            finalize_auto_compaction,
            reserve_tokens: COMPACTION_AUTO_RESERVE_TOKENS,
            model_call_id: &completion.model_call_id,
            now: Timestamp::now(),
        };
        self.store
            .update_meta(&completion.conversation_id, |conversation| {
                if conversation.token_details_max_tokens > 0 {
                    update.context_window_tokens = conversation.token_details_max_tokens;
                }
                token_usage::apply_token_state(conversation, &update);
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn record_turn_finalized(
        &self,
        completion: &PendingCompletion,
        status: &str,
    ) -> Result<(), String> {
        let aggregate = self
            .usage
            .lookup_event(&completion.request_id)?
            .unwrap_or_default();
        self.usage.upsert_event(UsageEvent {
            event_id: turn_event_id(
                &completion.conversation_id,
                completion.turn_seq,
                &completion.request_id,
            ),
            kind: KIND_TURN.into(),
            status: token_usage::normalize_turn_status(status),
            at: Timestamp::now(),
            input_tokens: aggregate.input_tokens,
            output_tokens: aggregate.output_tokens,
            cache_read_tokens: aggregate.cache_read_tokens,
            cache_write_tokens: aggregate.cache_write_tokens,
            usage_present: aggregate.usage_present,
            ..UsageEvent::default()
        })?;
        Ok(())
    }

    /// Go `syncSummaryCarryForward`: the in-memory checkpoint conversation is
    /// written back to the record. Rust's history writes are synchronous, so
    /// the record is the checkpoint conversation already; this only checks
    /// that it is there.
    fn sync_summary(&self, completion: &PendingCompletion) -> Result<(), String> {
        if completion.conversation_id.trim().is_empty()
            || completion.request_id.trim().is_empty()
            || completion.model_call_id.trim().is_empty()
        {
            return Ok(());
        }
        self.store
            .update_meta(&completion.conversation_id, |_conversation| Ok(()))
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Go `emitTurnSummary`: the sidebar summary of the turn. A failure here
    /// is logged in Go, never fatal, so this returns nothing.
    fn emit_turn_summary(&self, completion: &PendingCompletion) {
        if self.config.has_grok_build_profile || completion.model_call_id.trim().is_empty() {
            return;
        }
        {
            let state = self.state();
            if state.summary_emitted_turn == completion.turn_seq {
                return;
            }
        }
        let Some(latest_user_text) = self
            .broker
            .with(&self.request_id, |s| s.latest_user_text.clone())
        else {
            return;
        };
        // Go reads the pass's accumulated text after it was cleared, so the
        // summary falls back to the history's last assistant text.
        let Ok(conversation) = self.load_conversation() else {
            return;
        };
        let text = build_turn_summary_text(&latest_user_text, "", Some(&conversation));
        if text.trim().is_empty() {
            return;
        }
        if self.publish(events::summary_started()).is_err()
            || self.publish(events::summary(&text)).is_err()
            || self
                .publish(events::summary_completed(&completion.request_id))
                .is_err()
        {
            return;
        }
        self.state().summary_emitted_turn = completion.turn_seq;
    }

    /// Go `completeSuccessfulTurn`: the usage again (same event id, so the
    /// record is unchanged), the metadata entry, the finalized turn and the
    /// checkpoint that carries the completion.
    fn complete_turn(&self, completion: &PendingCompletion) -> Result<(), String> {
        self.record_provider_usage(completion, "completed", "")?;
        self.store
            .append(
                &completion.conversation_id,
                vec![completed_entry(
                    completion.turn_seq,
                    &completion.request_id,
                    &completion.model_call_id,
                )],
            )
            .map_err(|error| error.to_string())?;
        self.record_turn_finalized(completion, "completed")?;
        // Go only logs a summary-sync failure here; it must not turn a
        // completed turn into a failed one.
        let _ = self.sync_summary(completion);
        self.publish_checkpoint(true, TerminalAction::completion(Some(completion)))
    }

    /// Go `closeStreamWithOutputTruncation`: the partial reply is kept, the
    /// turn ends failed with a truncation the client can retry.
    fn fail_truncated(
        &self,
        completion: &PendingCompletion,
        finish_reason: &str,
    ) -> Result<(), String> {
        self.record_provider_usage(completion, "provider_error", OUTPUT_TRUNCATED_TEXT)?;
        self.store
            .append(
                &completion.conversation_id,
                vec![metadata_entry(
                    completion.turn_seq,
                    &completion.request_id,
                    OUTPUT_TRUNCATED_CODE,
                    &serde_json::json!({
                        "model_call_id": completion.model_call_id,
                        "finish_reason": finish_reason.trim(),
                    }),
                )],
            )
            .map_err(|error| error.to_string())?;
        self.record_turn_finalized(completion, OUTPUT_TRUNCATED_CODE)?;
        self.update_token_state(completion, false)?;
        self.fail_active_stream(
            completion,
            Failure {
                code: OUTPUT_TRUNCATED_CODE.into(),
                message: OUTPUT_TRUNCATED_TEXT.into(),
                trace_id: completion.request_id.trim().into(),
                app_error_code: OUTPUT_TRUNCATED_CODE.into(),
                disposition: "retryable".into(),
                retry_attempts: i64::from(completion.provider_pass.max(0)),
            },
        )
    }

    fn fail_stream(&self, code: &str, cause: &str) -> Result<(), String> {
        let completion = self
            .broker
            .with(&self.request_id, |s| PendingCompletion {
                conversation_id: s.conversation_id.clone(),
                request_id: s.request_id.clone(),
                turn_seq: s.turn_seq,
                ..PendingCompletion::default()
            })
            .unwrap_or_default();
        self.fail_active_stream(
            &completion,
            Failure {
                code: code.trim().into(),
                message: cause.trim().into(),
                trace_id: self.request_id.clone(),
                ..Failure::default()
            },
        )
    }

    /// Go `failActiveStreamWithDetails`, without the pieces that are not
    /// ported yet (provider-400 recovery state, delegation cancel).
    fn fail_active_stream(
        &self,
        completion: &PendingCompletion,
        failure: Failure,
    ) -> Result<(), String> {
        self.broker.set_phase(&self.request_id, Phase::Failed);
        let _ = self.sync_summary(completion);
        self.publish_checkpoint(true, TerminalAction::None)?;
        self.broker
            .fail_with(&self.request_id, failure)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Go `publishCheckpointWithOptionsAndAction`, without the rate limit
    /// (its timer belongs to the timer unit): a duplicate non-forced wire is
    /// still skipped, everything else goes through blob sync.
    fn publish_checkpoint(&self, force: bool, terminal: TerminalAction) -> Result<(), String> {
        let conversation = self.load_conversation()?;
        let mut projection =
            checkpoint_projection::project(&conversation, &self.config.compiler.today)?;
        self.rewrite_token_details(&conversation, &mut projection);
        let message = events::checkpoint(Some(&projection.state));
        let wire = message.encode_to_vec();
        let hash = hex::encode(Sha256::digest(&wire));
        {
            let mut state = self.state();
            if !force && state.last_checkpoint_hash == hash && state.last_checkpoint_sent {
                return Ok(());
            }
            state.last_checkpoint_hash = hash;
            state.last_checkpoint_sent = true;
        }
        let ids: Vec<&[u8]> = projection
            .blobs
            .iter()
            .map(|blob| blob.id.as_slice())
            .collect();
        let conversation_id = conversation.conversation_id.clone();
        let queued = {
            let mut state = self.state();
            let DriverState {
                blob_sync,
                blob_cache,
                ..
            } = &mut *state;
            blob_sync.queue(projection.state.clone(), &ids, terminal, |id| {
                blob_cache.confirmed(&conversation_id, id, SystemTime::now())
            })
        };
        if queued.checkpointing {
            self.broker
                .set_phase(&self.request_id, Phase::Checkpointing);
            if let Some(tx) = &self.wake_driver {
                let _ = tx.try_send(());
            }
        }
        for write in &queued.writes {
            let blob = &projection.blobs[write.index];
            self.publish(events::set_checkpoint_blob(
                write.request_id,
                &blob.id,
                &blob.data,
            ))?;
        }
        self.publish_ready_checkpoint()
    }

    /// What the client is shown of the token state (Go
    /// `rewriteCheckpointTokenDetailsForClient`): the window the model really
    /// has, the used tokens raised by what the compiled prompt measures, and
    /// the breakdown of the prompt.
    fn rewrite_token_details(
        &self,
        conversation: &ConversationFile,
        projection: &mut CheckpointProjection,
    ) {
        let details = projection
            .state
            .token_details
            .get_or_insert_with(Default::default);
        let max_tokens = if conversation.token_details_max_tokens > 0 {
            conversation.token_details_max_tokens
        } else {
            clamp_to_u32(self.config.context_window_tokens)
        };
        details.max_tokens = max_tokens.max(1);
        let Some((mode, latest_user_text, model_name)) = self.broker.with(&self.request_id, |s| {
            (
                s.mode,
                s.latest_user_text.clone(),
                s.selected.model_name.clone(),
            )
        }) else {
            return;
        };
        let Ok(compiled) =
            self.config
                .compiler
                .compile(conversation, mode, &latest_user_text, &model_name)
        else {
            return;
        };
        let messages = guard_compiled(compiled.messages);
        let tools = compiled.tools;
        let estimated = compaction::estimate_prompt_tokens(&messages, &tools);
        let mut used = details
            .used_tokens
            .max(conversation.token_details_used_tokens);
        if estimated > 0 {
            used = used.max(clamp_to_u32(estimated));
        }
        details.used_tokens = used;
        details.breakdown = checkpoint_breakdown(
            Some((messages.as_slice(), tools.as_slice())),
            details.used_tokens,
            details.max_tokens,
        );
    }

    /// The client answered a checkpoint blob write (Go
    /// `handleCheckpointBlobResult`). `None` means it stored the blob; an
    /// error string means its blob store refused it.
    pub fn answer_blob(&self, request_id: u32, error: Option<&str>) -> Result<(), String> {
        enum Next {
            Nothing,
            Check,
            Abandon(String),
        }
        let next = {
            let mut state = self.state();
            match state.blob_sync.answered(request_id, error) {
                Answer::Unknown | Answer::Refused => Next::Nothing,
                Answer::Stored { key } => {
                    if let Ok(conversation_id) = self.conversation_id() {
                        state
                            .blob_cache
                            .confirm(&conversation_id, &key, SystemTime::now());
                    }
                    Next::Check
                }
                Answer::Abandon { cause } => {
                    let _ = state.blob_sync.abandon();
                    Next::Abandon(cause)
                }
            }
        };
        match next {
            Next::Nothing => Ok(()),
            Next::Check => self.publish_ready_checkpoint(),
            Next::Abandon(cause) => self.fail_checkpoint_sync(&cause),
        }
    }

    /// What the checkpoint-blob timer does when it fires (Go
    /// `handleCheckpointBlobTimeout`).
    pub fn checkpoint_blobs_timed_out(&self) -> Result<(), String> {
        let timeout = self.state().blob_sync.timed_out();
        match timeout {
            Timeout::Check => self.publish_ready_checkpoint(),
            Timeout::Abandon { cause } => {
                let _ = self.state().blob_sync.abandon();
                self.fail_checkpoint_sync(&cause)
            }
        }
    }

    fn fail_context_window(&self) -> Result<(), String> {
        self.fail_without_checkpoint("resource_exhausted", CONTEXT_OVERFLOW_MESSAGE)
    }

    fn fail_checkpoint_sync(&self, cause: &str) -> Result<(), String> {
        self.fail_without_checkpoint("checkpoint_sync_error", cause)
    }

    /// 本地拦截或写入确认失败时，只结算失败轮次，不再发起新的写入确认。
    fn fail_without_checkpoint(&self, code: &str, cause: &str) -> Result<(), String> {
        self.broker.set_phase(&self.request_id, Phase::Failed);
        if let Some(completion) = self.broker.with(&self.request_id, |s| PendingCompletion {
            conversation_id: s.conversation_id.clone(),
            request_id: s.request_id.clone(),
            turn_seq: s.turn_seq,
            ..Default::default()
        }) {
            let _ = self.record_turn_finalized(&completion, "failed");
        }
        self.broker
            .fail(&self.request_id, code, cause)
            .map_err(|error| error.to_string())
    }

    /// Go `publishReadyCheckpoint`: once every blob the checkpoint names is
    /// confirmed, it is sent and its terminal action carried out.
    fn publish_ready_checkpoint(&self) -> Result<(), String> {
        let ready = {
            let Ok(conversation_id) = self.conversation_id() else {
                return Ok(());
            };
            let mut state = self.state();
            let DriverState {
                blob_sync,
                blob_cache,
                ..
            } = &mut *state;
            blob_sync.take_ready(|id| blob_cache.confirmed(&conversation_id, id, SystemTime::now()))
        };
        let Some(ready) = ready else {
            return Ok(());
        };
        self.publish(events::checkpoint(Some(&ready.state)))?;
        match ready.terminal {
            TerminalAction::None => Ok(()),
            TerminalAction::Complete(completion) => {
                finish_after_checkpoint(&self.broker, &self.request_id, &completion.usage)
                    .map_err(|error| error.to_string())
            }
            TerminalAction::Cancel(message) => {
                self.broker.set_phase(&self.request_id, Phase::Canceled);
                // A canceled turn reports no usage; a publish failure here is
                // not fatal in Go.
                let _ = self.publish(events::turn_ended(0, 0, 0, 0));
                self.broker
                    .cancel(&self.request_id, &message)
                    .map_err(|error| error.to_string())
            }
        }
    }
}
