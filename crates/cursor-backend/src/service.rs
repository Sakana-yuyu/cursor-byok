//! Unified local forwarder service (Go `internal/backend/forwarder/service.go`).
//!
//! Coordinates the active stream broker, per-stream actors and drivers,
//! conversation history store, usage store, parent-link registry, codebase
//! index, MCP registry, delegation scheduler, and model provider launcher.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use cursor_core::historymetrics::ProviderSpendScope;
use cursor_proto::agent::v1::{AgentClientMessage, AgentMode, AgentServerMessage};
use cursor_proto::aiserver::v1::{
    BidiAppendRequest, BidiAppendResponse, ClassifyDraftRequest, ClassifyDraftResponse,
    WriteGitCommitMessageRequest, WriteGitCommitMessageResponse,
};

use crate::actor::Actor;
use crate::append_sequence::AppendSequences;
use crate::background_shells::BackgroundShellRegistry;
use crate::broker::{Broker, Event, Subscription};
use crate::codebase_index::CodebaseIndexStore;
use crate::commit_message;
use crate::config::ConfigManager;
use crate::delegation_scheduler::{self, Scheduler as DelegationScheduler};
use crate::draft_classify;
use crate::history::{ConversationFile, ConversationFileStore};
use crate::mcp_registry::Registry as McpRegistry;
use crate::model::types::{Message as ModelMessage, StreamRequest};
use crate::parent_link::{
    ChildParentLinkRegistry, HEADER_PARENT_AGENT_TOOL_CALL_ID, HEADER_PARENT_REQUEST_ID,
    HEADER_ROOT_PARENT_REQUEST_ID, parse_child_parent_link,
};
use crate::prompt_compile::DefaultCompiler;
use crate::protocol;
use crate::provider_launcher::RouterProviderLauncher;
use crate::run_queue::RunQueue;
use crate::runtime::Runtime;
use crate::service_bootstrap::BootstrapSeams;
use crate::service_cancel::CancelIntent;
use crate::service_intent::{InboundIntent, IntentSeams, StreamSnapshot, decode_inbound_intent};
use crate::service_prepare::{PrepareSeams, prepare_turn_plan};
use crate::stream_driver::{DriverConfig, ProviderLauncher, StreamDriver};
use crate::stream_handler::{MetadataInput, Requests, StreamCommand, StreamHandler};
use crate::usage_store::UsageStore;
use crate::user_rules::UserRuleStore;

/// Per-stream live handle held by `ForwarderService`.
struct StreamHandle<L: ProviderLauncher> {
    actor: Actor<StreamCommand, String>,
    requests: Arc<Mutex<Requests>>,
    driver: Arc<StreamDriver<L>>,
}

type StreamMap<L> = HashMap<String, Arc<StreamHandle<Arc<L>>>>;

/// Non-sensitive model summary exposed to the VS Code / Cursor extension contract.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentContractModel {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    pub context_window_tokens: i64,
    pub reasoning_effort: String,
    pub fast_mode: bool,
}

/// Retained snapshot of a delegated task for UI inspection.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationTaskSnapshot {
    pub id: String,
    pub description: String,
    pub parent_request_id: String,
    pub model_id: String,
    pub model_name: String,
    pub status: String,
    pub error: String,
}

/// The local forwarder service that handles Cursor's AgentService, BidiService,
/// AiService, ComposerSuggestionsService, RepositoryService, and UploadService.
pub struct ForwarderService<L: ProviderLauncher + 'static = RouterProviderLauncher> {
    history_root: PathBuf,
    configs: Arc<ConfigManager>,
    store: Arc<ConversationFileStore>,
    usage: Arc<UsageStore>,
    broker: Broker,
    run_queue: Arc<Mutex<RunQueue<crate::inbound::Intent>>>,
    parent_links: Arc<Mutex<ChildParentLinkRegistry>>,
    codebase_index: Arc<CodebaseIndexStore>,
    user_rules: Arc<UserRuleStore>,
    mcp_registry: Arc<McpRegistry>,
    background_shells: Arc<BackgroundShellRegistry>,
    delegation_scheduler: Arc<DelegationScheduler<String>>,
    launcher: Arc<L>,
    streams: Arc<Mutex<StreamMap<L>>>,
    append_sequences: AppendSequences,
    recent_workspace_root: RwLock<String>,
}

impl ForwarderService<RouterProviderLauncher> {
    /// Creates a production `ForwarderService` backed by the given history directory and config manager.
    pub fn new(
        history_root: impl Into<PathBuf>,
        configs: Arc<ConfigManager>,
    ) -> Result<Self, String> {
        let launcher = Arc::new(RouterProviderLauncher::new(Arc::clone(&configs))?);
        Self::with_launcher(history_root, configs, launcher)
    }

    /// Generates a git commit message via the configured local provider.
    pub async fn write_git_commit_message(
        &self,
        req: &WriteGitCommitMessageRequest,
        language: &str,
    ) -> Result<WriteGitCommitMessageResponse, String> {
        let raw_diffs: Vec<String> = req
            .diffs
            .iter()
            .filter_map(|d| {
                let s = d.trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                }
            })
            .collect();
        let diffs = commit_message::truncate_diffs(
            &raw_diffs,
            commit_message::DIFF_TOTAL_LIMIT,
            commit_message::SINGLE_DIFF_LIMIT,
        );
        let prompt_messages = commit_message::build_prompt(
            language,
            &req.previous_commit_messages,
            req.explicit_context.as_ref(),
            &diffs,
        )?;
        let cfg = self.configs.current();
        let model_id = cfg
            .model_adapters
            .iter()
            .find(|a| !a.disabled)
            .map(|a| a.id.clone())
            .unwrap_or_default();
        let messages = prompt_messages
            .into_iter()
            .map(|m| ModelMessage {
                role: m.role,
                content: m.content,
                ..Default::default()
            })
            .collect();
        let stream_req = StreamRequest {
            model_call_id: format!("commit-{}", now_unix_ms()),
            model_id,
            max_tokens: 512,
            messages,
            ..Default::default()
        };
        let raw = self.launcher.stream_oneshot(&stream_req).await?;
        let cleaned = commit_message::clean_generated(&raw);
        Ok(WriteGitCommitMessageResponse {
            commit_message: cleaned,
        })
    }
}

impl<L: ProviderLauncher + 'static> ForwarderService<L> {
    /// Creates a `ForwarderService` with a custom `ProviderLauncher` (useful for tests).
    pub fn with_launcher(
        history_root: impl Into<PathBuf>,
        configs: Arc<ConfigManager>,
        launcher: Arc<L>,
    ) -> Result<Self, String> {
        let history_root = history_root.into();
        let _ = std::fs::create_dir_all(&history_root);
        let store = Arc::new(ConversationFileStore::new(history_root.clone()));
        let usage = Arc::new(UsageStore::new(&history_root.to_string_lossy()));
        let codebase_index = Arc::new(CodebaseIndexStore::new(
            &history_root.join("codebase-index").to_string_lossy(),
        ));
        let user_rules = Arc::new(UserRuleStore::new(
            &history_root.join("user-rules").to_string_lossy(),
        ));
        let mcp_registry = Arc::new(McpRegistry::new(crate::mcp_client::connector()));
        let delegation_scheduler = Arc::new(DelegationScheduler::new(
            delegation_scheduler::Config::default(),
            Arc::new(|_cancel, _req| {
                Box::pin(async { delegation_scheduler::TaskResult::default() })
            }),
        ));
        let broker = Broker::new();
        let streams = Arc::new(Mutex::new(HashMap::new()));
        let weak = Arc::downgrade(&streams);
        broker.on_removed(move |removed| {
            // 在最后一个订阅者退出、保留期结束后一起释放会话及后台接收任务。
            if let Some(streams) = weak.upgrade() {
                streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&removed.request_id);
            }
        });
        Ok(Self {
            history_root,
            configs,
            store,
            usage,
            broker,
            run_queue: Arc::new(Mutex::new(RunQueue::new())),
            parent_links: Arc::new(Mutex::new(ChildParentLinkRegistry::default())),
            codebase_index,
            user_rules,
            mcp_registry,
            background_shells: Arc::new(BackgroundShellRegistry::default()),
            delegation_scheduler,
            launcher,
            streams,
            append_sequences: AppendSequences::default(),
            recent_workspace_root: RwLock::new(String::new()),
        })
    }

    pub fn history_root(&self) -> &Path {
        &self.history_root
    }

    pub fn configs(&self) -> &Arc<ConfigManager> {
        &self.configs
    }

    pub fn store(&self) -> &Arc<ConversationFileStore> {
        &self.store
    }

    pub fn usage(&self) -> &Arc<UsageStore> {
        &self.usage
    }

    pub fn broker(&self) -> &Broker {
        &self.broker
    }

    pub fn codebase_index(&self) -> &Arc<CodebaseIndexStore> {
        &self.codebase_index
    }

    pub fn user_rules(&self) -> &Arc<UserRuleStore> {
        &self.user_rules
    }

    pub fn mcp_registry(&self) -> &Arc<McpRegistry> {
        &self.mcp_registry
    }

    pub fn background_shells(&self) -> &Arc<BackgroundShellRegistry> {
        &self.background_shells
    }

    pub fn recent_workspace_root(&self) -> String {
        self.recent_workspace_root
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_recent_workspace_root(&self, root: impl Into<String>) {
        let root = root.into();
        if !root.trim().is_empty() {
            *self
                .recent_workspace_root
                .write()
                .unwrap_or_else(|e| e.into_inner()) = root;
        }
    }

    /// Records HTTP subagent parent-link headers sent on a child RunSSE call.
    pub fn record_parent_link_headers(&self, request_id: &str, headers: &http::HeaderMap) {
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
        };
        let link = parse_child_parent_link(
            get(HEADER_PARENT_REQUEST_ID),
            get(HEADER_ROOT_PARENT_REQUEST_ID),
            get(HEADER_PARENT_AGENT_TOOL_CALL_ID),
        );
        self.parent_links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remember(request_id, link, now_unix_secs());
    }

    /// Returns whether a conversation or request currently has a live stream.
    pub fn has_active_conversation(&self, conversation_id: &str, request_id: &str) -> bool {
        let req = request_id.trim();
        if !req.is_empty()
            && self
                .broker
                .with(req, |s| !s.status.is_terminal())
                .unwrap_or(false)
        {
            return true;
        }
        let conv = conversation_id.trim();
        if conv.is_empty() {
            return false;
        }
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .any(|id| {
                self.broker
                    .with(id, |s| !s.status.is_terminal() && s.conversation_id == conv)
                    .unwrap_or(false)
            })
    }

    /// Returns non-sensitive model summaries for `/agent/v1/models`.
    pub fn agent_contract_models(&self) -> Vec<AgentContractModel> {
        let cfg = self.configs.current();
        cfg.model_adapters
            .iter()
            .filter_map(|adapter| {
                let id = adapter.id.trim();
                let model_id = adapter.model_id.trim();
                if id.is_empty() || model_id.is_empty() {
                    return None;
                }
                let name = if adapter.display_name.trim().is_empty() {
                    model_id.to_string()
                } else {
                    adapter.display_name.trim().to_string()
                };
                let provider = if !adapter.supplier_id.trim().is_empty() {
                    adapter.supplier_id.trim().to_string()
                } else if !adapter.kind.trim().is_empty() {
                    adapter.kind.trim().to_string()
                } else {
                    adapter.source.trim().to_string()
                };
                Some(AgentContractModel {
                    id: id.to_string(),
                    name,
                    provider,
                    model_id: model_id.to_string(),
                    context_window_tokens: adapter.context_window_tokens,
                    reasoning_effort: adapter.reasoning_effort.clone(),
                    fast_mode: adapter.fast_mode,
                })
            })
            .collect()
    }

    /// Handles `ComposerSuggestionsService/ClassifyDraft`.
    pub fn classify_draft(
        &self,
        req: &ClassifyDraftRequest,
    ) -> Result<ClassifyDraftResponse, String> {
        draft_classify::classify_draft(req)
    }

    /// Handles `BidiService/BidiAppend` — decodes the client message and routes it to the stream actor.
    pub async fn handle_bidi_append(
        &self,
        req: &BidiAppendRequest,
    ) -> Result<BidiAppendResponse, String> {
        self.handle_bidi_append_from(req, false).await
    }

    pub(crate) async fn handle_bidi_append_from(
        &self,
        req: &BidiAppendRequest,
        grok: bool,
    ) -> Result<BidiAppendResponse, String> {
        let request_id = protocol::append_request_id(req);
        if request_id.is_empty() {
            return Err("request_id is required".into());
        }
        // 未提供正序号的旧版客户端仍可直接追加。缺包时限时等待，避免阻塞后续独立请求。
        let _ticket = if req.append_seqno > 0 {
            let ticket = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                self.append_sequences
                    .acquire(request_id, req.append_seqno as u64),
            )
            .await
            .map_err(|_| "等待前一条客户端消息超时")?;
            if ticket.is_none() {
                return Ok(BidiAppendResponse {});
            }
            ticket
        } else {
            None
        };
        let appended =
            protocol::decode_append(&req.data, &req.data_binary).map_err(|e| e.to_string())?;
        if let Some(message) = appended.message {
            self.handle_client_message_from(request_id, message, grok)
                .await?;
        }
        Ok(BidiAppendResponse {})
    }

    /// Routes a decoded `AgentClientMessage` to the appropriate stream actor and drains driver effects.
    pub async fn handle_client_message(
        &self,
        request_id: &str,
        message: AgentClientMessage,
    ) -> Result<(), String> {
        self.handle_client_message_from(request_id, message, false)
            .await
    }

    pub(crate) async fn handle_client_message_from(
        &self,
        request_id: &str,
        message: AgentClientMessage,
        grok: bool,
    ) -> Result<(), String> {
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return Err("request_id is required".into());
        }

        // 只确认实际写入成功的检查点，读取结果不能代替写入确认。
        if let Some(cursor_proto::agent::v1::agent_client_message::Message::KvClientMessage(kv)) =
            &message.message
        {
            if let Some(cursor_proto::agent::v1::kv_client_message::Message::SetBlobResult(result)) =
                &kv.message
                && let Some(handle) = self.existing_stream(request_id)
            {
                handle
                    .driver
                    .answer_blob(kv.id, result.error.as_ref().map(|_| "客户端拒绝写入检查点"))?;
            }
            return Ok(());
        }

        // Handle ExecClientMessage / ExecClientControlMessage / InteractionResponse directly on existing actor.
        match &message.message {
            Some(cursor_proto::agent::v1::agent_client_message::Message::ExecClientMessage(
                exec,
            )) => {
                if let Some(handle) = self.existing_stream(request_id) {
                    let _ = handle
                        .actor
                        .post_wait(StreamCommand::ExecResult(Box::new(exec.clone())))
                        .await;
                    let _ = handle.driver.drain(&handle.actor, &handle.requests).await;
                }
                return Ok(());
            }
            Some(
                cursor_proto::agent::v1::agent_client_message::Message::ExecClientControlMessage(
                    ctrl,
                ),
            ) => {
                if let Some(handle) = self.existing_stream(request_id) {
                    let _ = handle
                        .actor
                        .post_wait(StreamCommand::ExecControl(Box::new(ctrl.clone())))
                        .await;
                    let _ = handle.driver.drain(&handle.actor, &handle.requests).await;
                }
                return Ok(());
            }
            Some(cursor_proto::agent::v1::agent_client_message::Message::InteractionResponse(
                resp,
            )) => {
                if let Some(handle) = self.existing_stream(request_id) {
                    let _ = handle
                        .actor
                        .post_wait(StreamCommand::InteractionResult(Box::new(resp.clone())))
                        .await;
                    let _ = handle.driver.drain(&handle.actor, &handle.requests).await;
                }
                return Ok(());
            }
            _ => {}
        }

        // BidiAppend 和 Run 共用消息体，按实际的 protobuf 分支解析意图。
        let intent_seams = ServiceIntentSeams { service: self };
        let mut intent = decode_inbound_intent(
            request_id,
            &message,
            protocol::message_kind(&message),
            &intent_seams,
        )?;

        // Track recent workspace root from request context if available.
        if let Some(rc) = &intent.request_context
            && let Some(env) = &rc.env
            && let Some(first) = env.workspace_paths.first()
        {
            self.set_recent_workspace_root(first.clone());
        }

        match intent.kind.as_str() {
            "cancel" => {
                if let Some(handle) = self.existing_stream(request_id) {
                    let cancel = CancelIntent {
                        reason: "client_cancel".into(),
                        ..Default::default()
                    };
                    let _ = handle.actor.post_wait(StreamCommand::Cancel(cancel)).await;
                    let _ = handle.driver.drain(&handle.actor, &handle.requests).await;
                }
                Ok(())
            }
            "metadata" => {
                if let Some(handle) = self.existing_stream(request_id) {
                    let input = MetadataInput {
                        kind: intent.kind.clone(),
                        starts_run: intent.starts_run,
                        has_explicit_mode: intent.has_explicit_mode,
                        mode: AgentMode::try_from(intent.mode).unwrap_or(AgentMode::Agent),
                        mode_source: intent.mode_source.as_str().to_owned(),
                        client_message: Some(Box::new(message)),
                    };
                    let _ = handle
                        .actor
                        .post_wait(StreamCommand::Metadata(Box::new(input)))
                        .await;
                    let _ = handle.driver.drain(&handle.actor, &handle.requests).await;
                }
                Ok(())
            }
            "run" | "prewarm" => {
                if grok {
                    let cfg = self.configs.current();
                    let selected = self.configs.grok_override(&cfg, &intent.conversation_id);
                    apply_grok_selection(&cfg, &mut intent, selected.as_ref())?;
                }
                let plan = self.build_turn_plan(&mut intent, false)?;
                let handle = self.ensure_stream(request_id, grok, &intent.model_id);
                let turn_seq = plan.turn_seq;
                handle
                    .actor
                    .post_wait(StreamCommand::Run(Box::new(plan)))
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                // 运行命令打开会话后、渠道请求生成前，保留本轮用户选择。
                self.broker.with(request_id, |state| {
                    if state.turn_seq == turn_seq {
                        state.selected.thinking_effort = intent.thinking_effort;
                        state.selected.context_window_tokens =
                            intent.requested_context_window_tokens;
                        state.selected.max_mode = intent.max_mode;
                    }
                });
                handle.driver.drain(&handle.actor, &handle.requests).await?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn build_turn_plan(
        &self,
        intent: &mut InboundIntent,
        reuse_active: bool,
    ) -> Result<crate::service_run_effects::TurnPlan, String> {
        let resolve_budget = |model_id: &str, _thinking: &str, requested: i32| {
            if requested > 0 {
                requested as i64
            } else {
                self.resolve_context_window(model_id)
            }
        };
        let parent_links = &self.parent_links;
        let lookup_parent = |req_id: &str| {
            parent_links
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lookup(req_id)
                .cloned()
        };
        let resolve_conv = |req_id: &str| {
            self.broker
                .with(req_id, |s| s.conversation_id.clone())
                .unwrap_or_default()
        };
        let read_disk_blobs = |ids: &[String]| -> Result<HashMap<String, Vec<u8>>, String> {
            if ids.is_empty() {
                return Ok(HashMap::new());
            }
            let Ok(db_path) = cursor_platform::disk_kv::resolve_cursor_state_db_path() else {
                return Ok(HashMap::new());
            };
            if !db_path.is_file() {
                return Ok(HashMap::new());
            }
            Ok(
                cursor_platform::disk_kv::read_disk_kv_blobs_from_path(&db_path, ids)
                    .unwrap_or_default(),
            )
        };
        let enrich = |intent: &mut InboundIntent| {
            if let Some(rc) = intent.request_context.as_mut() {
                crate::agentsmd::add_agents_files(rc);
                let ws_root = crate::agentsmd::workspace_root(rc);
                if !ws_root.is_empty() {
                    crate::asset_enrichment::preserve_request_context_workspace_root(rc, &ws_root);
                }
            }
        };
        let seams = PrepareSeams {
            bootstrap: BootstrapSeams {
                store: Some(&self.store),
                resolve_budget_tokens: &resolve_budget,
                parent_link_for: &lookup_parent,
                conversation_for_request: &resolve_conv,
                read_disk_kv: &read_disk_blobs,
            },
            enrich_request_context: &enrich,
        };
        prepare_turn_plan(intent, &seams, reuse_active)
    }

    fn resolve_context_window(&self, model_id: &str) -> i64 {
        let channels = self.configs.resolve_channels(model_id);
        channels
            .first()
            .map(|c| c.context_window_tokens)
            .filter(|&w| w > 0)
            .unwrap_or(crate::token_usage::DEFAULT_RESOLVED_CONTEXT_WINDOW_TOKENS)
    }

    fn existing_stream(&self, request_id: &str) -> Option<Arc<StreamHandle<Arc<L>>>> {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(request_id)
            .cloned()
    }

    fn ensure_stream(
        &self,
        request_id: &str,
        grok: bool,
        model_id: &str,
    ) -> Arc<StreamHandle<Arc<L>>> {
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(request_id) {
            return Arc::clone(existing);
        }
        let requests = Arc::new(Mutex::new(Requests::default()));
        let handler = StreamHandler {
            request_id: request_id.to_string(),
            store: Arc::clone(&self.store),
            broker: self.broker.clone(),
            runtime: Runtime::default(),
            checkpoint_initialized: false,
            requests: Arc::clone(&requests),
            compiler: DefaultCompiler {
                today: String::new(),
                sections: Default::default(),
            },
            delegation: None,
        };
        let actor = Actor::spawn(handler);
        let channels = self.configs.resolve_channels(model_id);
        let max_tokens = channels.first().map_or(0, |channel| channel.max_tokens);
        let driver_config = DriverConfig {
            compiler: DefaultCompiler {
                today: String::new(),
                sections: Default::default(),
            },
            context_window_tokens: channels
                .first()
                .map(|channel| channel.context_window_tokens)
                .filter(|window| *window > 0)
                .unwrap_or(crate::token_usage::DEFAULT_RESOLVED_CONTEXT_WINDOW_TOKENS),
            configured_max_tokens: max_tokens,
            configured_from_channel: max_tokens > 0,
            has_grok_build_profile: grok,
        };
        let driver = StreamDriver::new(
            request_id.to_string(),
            Arc::clone(&self.store),
            Arc::clone(&self.usage),
            self.broker.clone(),
            Arc::clone(&self.launcher),
            driver_config,
        )
        .start_live(actor.clone(), Arc::clone(&requests));
        let handle = Arc::new(StreamHandle {
            actor,
            requests,
            driver,
        });
        guard.insert(request_id.to_string(), Arc::clone(&handle));
        handle
    }

    /// Subscribes to server messages for a RunSSE stream.
    pub fn subscribe_stream(&self, request_id: &str) -> Result<Subscription, String> {
        self.broker.subscribe(request_id).map_err(|e| e.to_string())
    }

    /// Reads backlog events from cursor for a RunSSE subscriber.
    pub fn read_stream_events(
        &self,
        request_id: &str,
        cursor: usize,
    ) -> Result<Vec<Event>, String> {
        self.broker
            .read(request_id, cursor)
            .map_err(|e| e.to_string())
    }

    pub fn unsubscribe_stream(&self, request_id: &str, subscriber_id: &str) {
        self.broker.unsubscribe(request_id, subscriber_id);
    }

    /// Clears recorded spend for a provider scope.
    pub fn clear_provider_spend(&self, scope: &ProviderSpendScope) -> Result<(), String> {
        self.usage
            .clear_provider_spend(scope)
            .map_err(|e| e.to_string())
    }

    /// Resets all recorded usage metrics.
    pub fn reset_usage_metrics(&self) -> Result<(), String> {
        self.usage.reset().map_err(|e| e.to_string())
    }

    /// Lists retained delegated task snapshots.
    pub fn delegation_task_snapshots(&self) -> Vec<DelegationTaskSnapshot> {
        self.delegation_scheduler
            .snapshots()
            .into_iter()
            .map(|s| DelegationTaskSnapshot {
                id: s.id,
                description: s.description,
                parent_request_id: s.parent_request_id,
                model_id: s.model_id,
                model_name: s.model_name,
                status: s.status.name().to_string(),
                error: s.error,
            })
            .collect()
    }

    /// Cancels a delegated worker by its task ID.
    pub fn cancel_delegation_task(&self, task_id: &str) -> bool {
        self.delegation_scheduler.cancel_if_active(task_id)
    }

    /// Gracefully shuts down active streams, run queue, and delegation scheduler.
    pub fn shutdown(&self) {
        self.run_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close();
        for snap in self.delegation_scheduler.snapshots() {
            if !snap.status.is_terminal() {
                let _ = self.delegation_scheduler.cancel(&snap.id);
            }
        }
        let handles: Vec<String> = self
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(k, _)| k)
            .collect();
        for request_id in handles {
            let _ = self.broker.cancel(&request_id, "service shutting down");
        }
        let _ = self.usage.flush();
    }
}

struct ServiceIntentSeams<'a, L: ProviderLauncher + 'static> {
    service: &'a ForwarderService<L>,
}

impl<L: ProviderLauncher + 'static> IntentSeams for ServiceIntentSeams<'_, L> {
    fn has_active_conversation(&self, conversation_id: &str, request_id: &str) -> bool {
        self.service
            .has_active_conversation(conversation_id, request_id)
    }

    fn load_conversation_for_resume_guard(
        &self,
        conversation_id: &str,
    ) -> Option<ConversationFile> {
        self.service.store.load(conversation_id).ok().flatten()
    }

    fn resolve_model_name(&self, message: &AgentClientMessage, model_id: &str) -> String {
        let name = crate::context_selection::extract_requested_model_name(message);
        if !name.is_empty() {
            return name;
        }
        let channels = self.service.configs.resolve_channels(model_id);
        if let Some(first) = channels.first()
            && !first.name.trim().is_empty()
        {
            return first.name.trim().to_string();
        }
        model_id.trim().to_string()
    }

    fn stream_snapshot(&self, request_id: &str) -> Option<StreamSnapshot> {
        self.service.broker.with(request_id, |s| StreamSnapshot {
            conversation_id: s.conversation_id.clone(),
            model_id: s.selected.model_id.clone(),
            model_name: s.selected.model_name.clone(),
            thinking_effort: s.selected.thinking_effort.clone(),
            max_mode: s.selected.max_mode,
            requested_context_window_tokens: s.selected.context_window_tokens,
            mode: s.mode as i32,
            ..Default::default()
        })
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Helper to build an `AgentServerMessage` heartbeat for SSE keepalive.
pub fn heartbeat_server_message() -> AgentServerMessage {
    crate::events::heartbeat()
}

// 按资料分别取默认渠道。明确选中的渠道失效时终止本轮，禁止静默改发给其他供应商。
fn apply_grok_selection(
    cfg: &crate::config::Config,
    intent: &mut InboundIntent,
    chat_choice: Option<&cursor_core::runtime::GrokBuildChoice>,
) -> Result<(), String> {
    let route = &cfg.routing;
    if route.mode != "local" {
        return Ok(());
    }
    let (selected, effort) = if let Some(choice) = chat_choice {
        if !crate::config::grok_menu(cfg).accepts(choice) {
            return Err("Grok Build 对话所选模型或推理强度不可用，请重新选择".into());
        }
        (&choice.id, &choice.effort)
    } else if route.grok_build_profile == "local" {
        (
            &route.grok_build_local_model_id,
            &route.grok_build_local_effort,
        )
    } else {
        (&route.grok_build_model_id, &route.grok_build_effort)
    };
    let adapter = cfg
        .model_adapters
        .iter()
        .find(|a| {
            !a.disabled
                && !a.id.is_empty()
                && (a.source.is_empty() || a.source == "third_party")
                && (selected.is_empty() || a.id == *selected)
        })
        .ok_or("Grok Build 所选渠道不可用，请在助手中重新选择模型")?;
    intent.model_id.clone_from(&adapter.id);
    intent.model_name.clone_from(&adapter.display_name);
    if !effort.is_empty() {
        intent.thinking_effort.clone_from(effort);
    }
    if let Ok(window) = i32::try_from(adapter.context_window_tokens)
        && window > 0
        && (intent.requested_context_window_tokens <= 0
            || intent.requested_context_window_tokens > window)
    {
        intent.requested_context_window_tokens = window;
    }
    Ok(())
}

#[cfg(test)]
mod grok_selection_tests {
    use super::*;
    use crate::config::{ModelAdapterConfig, default_config};

    #[test]
    fn profiles_do_not_share_defaults_or_fall_back_after_removal() {
        let mut cfg = default_config();
        cfg.model_adapters = ["account-model", "local-model"]
            .map(|id| ModelAdapterConfig {
                id: id.into(),
                model_id: "shared-name".into(),
                context_window_tokens: 64000,
                ..Default::default()
            })
            .into();
        cfg.routing.grok_build_model_id = "account-model".into();
        cfg.routing.grok_build_local_model_id = "local-model".into();
        let mut intent = InboundIntent {
            requested_context_window_tokens: 200000,
            ..Default::default()
        };
        apply_grok_selection(&cfg, &mut intent, None).unwrap();
        assert_eq!(intent.model_id, "account-model");
        assert_eq!(intent.requested_context_window_tokens, 64000);
        cfg.routing.grok_build_profile = "local".into();
        apply_grok_selection(&cfg, &mut intent, None).unwrap();
        assert_eq!(intent.model_id, "local-model");
        let choice = cursor_core::runtime::GrokBuildChoice {
            id: "account-model".into(),
            effort: "low".into(),
        };
        apply_grok_selection(&cfg, &mut intent, Some(&choice)).unwrap();
        assert_eq!(intent.model_id, "account-model");
        assert_eq!(intent.thinking_effort, "low");
        cfg.model_adapters[0].disabled = true;
        assert!(apply_grok_selection(&cfg, &mut intent, Some(&choice)).is_err());
        cfg.model_adapters[0].disabled = false;
        cfg.model_adapters[1].disabled = true;
        assert!(apply_grok_selection(&cfg, &mut intent, None).is_err());
        cfg.model_adapters.pop();
        assert!(apply_grok_selection(&cfg, &mut intent, None).is_err());
        cfg.routing.mode = "upstream".into();
        intent.model_id = "client-model".into();
        apply_grok_selection(&cfg, &mut intent, None).unwrap();
        assert_eq!(intent.model_id, "client-model");
    }
}
