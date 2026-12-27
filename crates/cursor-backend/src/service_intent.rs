//! What an inbound client message means for the service (Go
//! `backend/forwarder/service_intent.go`'s `decodeInboundIntent` and its
//! guard helpers).
//!
//! The decode is pure except for four seams Go reaches into the service
//! for: whether a stream actively owns a conversation, the stored
//! conversation the resume guard reads, the channel layer's model name,
//! and the running stream's snapshot a conversation action inherits.
//! They are the [`IntentSeams`] trait so the decode itself is testable
//! end to end.

use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, ConversationStateStructure, ExecClientControlMessage,
    ExecClientMessage, InteractionResponse, KvClientMessage, ModelDetails, PreFetchedBlob,
    RequestContext, RequestedModel, UserMessage,
};
use prost::Message as _;

use crate::blob_images::{build_prefetched_blob_map, hydrate_selected_image_blobs};
use crate::context_selection::{
    extract_requested_max_mode, extract_requested_model_id, extract_runtime_thinking_effort,
    parse_requested_context_window_tokens,
};
use crate::history::ConversationFile;
use crate::intent_extract::{
    ModeSource, conversation_action_starts_run, extract_conversation_action_mode,
    extract_conversation_action_request_context, extract_conversation_action_user_message,
    extract_effective_prewarm_request_context, extract_effective_run_request_context,
    extract_prewarm_mode, extract_request_context, extract_run_mode, extract_user_message,
    resolve_inbound_manual_compaction,
};
use crate::service_subagent::{
    OverrideSelection, clone_selected_subagent_model_details, clone_selected_subagent_models,
    clone_subagent_model_overrides, parse_subagent_model_overrides,
};

/// The snapshot of a running stream a conversation action inherits (the
/// fields Go copies under the stream's lock).
#[derive(Debug, Clone, Default)]
pub struct StreamSnapshot {
    pub conversation_id: String,
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    pub max_mode: bool,
    pub requested_context_window_tokens: i32,
    pub subagent_model_overrides: std::collections::BTreeMap<String, OverrideSelection>,
    pub selected_subagent_models: Vec<RequestedModel>,
    pub selected_subagent_model_details: Vec<ModelDetails>,
    pub mode: i32,
    /// The checkpoint conversation's subagent type name, when there is one.
    pub checkpoint_subagent_type_name: String,
}

/// The service seams the decode reads (see the module docs). Production
/// wires these to the broker, the store, and the channel layer; tests
/// stub them.
pub trait IntentSeams {
    /// Go `hasActiveConversationStream`.
    fn has_active_conversation(&self, conversation_id: &str, request_id: &str) -> bool;
    /// Go `loadConversationForResumeGuard` — `None` for a missing or
    /// unreadable conversation alike, since the guard treats both as
    /// "don't ignore".
    fn load_conversation_for_resume_guard(&self, conversation_id: &str)
    -> Option<ConversationFile>;
    /// Go `resolveRequestedModelName`: the client-sent display name, or
    /// the channel resolution, or the bare model id.
    fn resolve_model_name(&self, message: &AgentClientMessage, model_id: &str) -> String;
    /// Go `broker.Get`: the running stream's snapshot for this request.
    fn stream_snapshot(&self, request_id: &str) -> Option<StreamSnapshot>;
}

/// Seams that answer as if nothing is running and nothing is stored —
/// what a cold service sees.
pub struct ColdSeams;

impl IntentSeams for ColdSeams {
    fn has_active_conversation(&self, _conversation_id: &str, _request_id: &str) -> bool {
        false
    }
    fn load_conversation_for_resume_guard(
        &self,
        _conversation_id: &str,
    ) -> Option<ConversationFile> {
        None
    }
    fn resolve_model_name(&self, message: &AgentClientMessage, model_id: &str) -> String {
        let name = crate::context_selection::extract_requested_model_name(message);
        if name.is_empty() {
            model_id.trim().to_owned()
        } else {
            name
        }
    }
    fn stream_snapshot(&self, _request_id: &str) -> Option<StreamSnapshot> {
        None
    }
}

/// What an inbound message decoded to (Go `InboundIntent`). Fields keep
/// their Go names in snake case.
#[derive(Debug, Clone, Default)]
pub struct InboundIntent {
    pub kind: String,
    pub request_id: String,
    pub conversation_id: String,
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    pub requested_context_window_tokens: i32,
    pub custom_system_prompt: String,
    pub max_mode: bool,
    pub mode: i32,
    pub has_explicit_mode: bool,
    pub mode_source: ModeSource,
    pub starts_run: bool,
    pub force_new_turn: bool,
    pub subagent_type_name: String,
    pub subagent_model_overrides: std::collections::BTreeMap<String, OverrideSelection>,
    pub selected_subagent_models: Vec<RequestedModel>,
    pub selected_subagent_model_details: Vec<ModelDetails>,
    pub conversation_state: Option<ConversationStateStructure>,
    pub pre_fetched_blobs: Vec<PreFetchedBlob>,
    pub user_message: Option<UserMessage>,
    pub request_context: Option<RequestContext>,
    pub mcp_tools_provided: bool,
    pub client_message: Option<AgentClientMessage>,
    pub exec_client_message: Option<ExecClientMessage>,
    pub exec_client_control_message: Option<ExecClientControlMessage>,
    pub interaction_response: Option<InteractionResponse>,
    pub kv_client_message: Option<KvClientMessage>,
    pub cancel_reason: String,
    pub cancel_terminal_status: String,
    pub ignored_reason: String,
    pub prewarm: bool,
    /// `Some(instruction)` when a manual compaction is requested.
    pub manual_compaction: Option<String>,
}

/// Go `requestContextHasPayload`.
pub fn request_context_has_payload(request_context: Option<&RequestContext>) -> bool {
    let Some(context) = request_context else {
        return false;
    };
    context.encoded_len() > 0
}

/// Whether an empty resume of this conversation can be ignored (Go
/// `emptyResumeCanBeIgnoredForConversation`): the loop finished or never
/// started.
pub fn empty_resume_can_be_ignored(conversation: &ConversationFile) -> bool {
    let status = conversation.current_loop_status.trim();
    if status.is_empty() {
        return conversation.current_request_id.trim().is_empty();
    }
    matches!(status, "completed" | "idle")
}

/// The full empty-resume guard (Go `shouldIgnoreEmptyResumeRunRequest`),
/// with the service reads factored into parameters.
pub fn should_ignore_empty_resume(
    action_is_resume: bool,
    user_message: Option<&UserMessage>,
    request_context: Option<&RequestContext>,
    state_pending_tool_calls: usize,
    conversation_id: &str,
    request_id: &str,
    seams: &impl IntentSeams,
) -> bool {
    if !action_is_resume {
        return false;
    }
    if user_message.is_some() || request_context_has_payload(request_context) {
        return false;
    }
    if state_pending_tool_calls > 0 {
        return false;
    }
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() || seams.has_active_conversation(conversation_id, request_id) {
        return false;
    }
    let Some(conversation) = seams.load_conversation_for_resume_guard(conversation_id) else {
        return false;
    };
    empty_resume_can_be_ignored(&conversation)
}

/// Go `decodeInboundIntent`. The decode is a total function over the
/// message kind; the error strings keep Go's wording.
pub fn decode_inbound_intent(
    request_id: &str,
    message: &AgentClientMessage,
    client_kind: &str,
    seams: &impl IntentSeams,
) -> Result<InboundIntent, String> {
    let mut intent = InboundIntent {
        request_id: request_id.trim().to_owned(),
        client_message: Some(message.clone()),
        ..Default::default()
    };
    match client_kind.trim() {
        "run_request" => {
            let Some(ClientMessage::RunRequest(run_request)) = message.message.as_ref() else {
                return Err("run_request payload is required".to_owned());
            };
            let conversation_id = run_request
                .conversation_id
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if conversation_id.is_empty() {
                return Err("conversation_id is required in run_request".to_owned());
            }
            intent.requested_context_window_tokens =
                parse_requested_context_window_tokens(run_request.requested_model.as_ref())?;
            intent.conversation_id = conversation_id;
            intent.conversation_state = run_request.conversation_state.clone();
            intent.pre_fetched_blobs = run_request.pre_fetched_blobs.clone();
            intent.user_message = extract_user_message(message).cloned();
            // Pasted images travel as blobs: fill them from the prefetched
            // blobs or the prompt build would drop them silently.
            if let Some(user_message) = intent.user_message.as_mut() {
                hydrate_selected_image_blobs(
                    user_message,
                    &build_prefetched_blob_map(&run_request.pre_fetched_blobs),
                );
            }
            let action_request_context = extract_request_context(message);
            intent.request_context = extract_effective_run_request_context(message);
            intent.mcp_tools_provided = run_request.mcp_tools.is_some()
                || action_request_context.is_some_and(|context| !context.tools.is_empty());
            let action_is_resume = run_request.action.as_ref().is_some_and(|action| {
                crate::intent_extract::conversation_action_is_resume(Some(action))
            });
            let pending_tool_calls = run_request
                .conversation_state
                .as_ref()
                .map(|state| state.pending_tool_calls.len())
                .unwrap_or(0);
            if should_ignore_empty_resume(
                action_is_resume,
                intent.user_message.as_ref(),
                action_request_context,
                pending_tool_calls,
                &intent.conversation_id,
                &intent.request_id,
                seams,
            ) {
                intent.kind = "metadata".to_owned();
                intent.starts_run = false;
                intent.has_explicit_mode = false;
                intent.mode_source = ModeSource::Unknown;
                intent.ignored_reason = "empty_resume_without_pending_continuation".to_owned();
                return finish_decode(intent, message);
            }
            intent.kind = "run".to_owned();
            intent.starts_run = true;
            let (mode, source, explicit) = extract_run_mode(message)?;
            intent.mode = mode as i32;
            intent.mode_source = source;
            intent.has_explicit_mode = explicit;
            intent.model_id = extract_requested_model_id(message);
            intent.thinking_effort = extract_runtime_thinking_effort(message);
            intent.custom_system_prompt = crate::prompt_guard::truncate_custom_system_prompt(
                run_request
                    .custom_system_prompt
                    .as_deref()
                    .unwrap_or_default(),
            );
            intent.max_mode = extract_requested_max_mode(message);
            intent.subagent_type_name = run_request
                .subagent_type_name
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned();
            intent.selected_subagent_models =
                clone_selected_subagent_models(&run_request.selected_subagent_models);
            intent.selected_subagent_model_details =
                clone_selected_subagent_model_details(&run_request.selected_subagent_model_details);
            let parsed = parse_subagent_model_overrides(&run_request.subagent_model_overrides);
            intent.subagent_model_overrides = parsed.overrides;
            if intent.model_id.is_empty() {
                intent.model_id = "default".to_owned();
            }
            intent.model_name = seams.resolve_model_name(message, &intent.model_id);
        }
        "prewarm_request" => {
            let Some(ClientMessage::PrewarmRequest(prewarm)) = message.message.as_ref() else {
                return Err("prewarm_request payload is required".to_owned());
            };
            let conversation_id = prewarm
                .conversation_id
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if conversation_id.is_empty() {
                return Err("conversation_id is required in prewarm_request".to_owned());
            }
            intent.requested_context_window_tokens =
                parse_requested_context_window_tokens(prewarm.requested_model.as_ref())?;
            intent.kind = "run".to_owned();
            intent.prewarm = true;
            intent.starts_run = true;
            intent.conversation_id = conversation_id;
            intent.subagent_type_name = prewarm
                .subagent_type_name
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned();
            intent.selected_subagent_models =
                clone_selected_subagent_models(&prewarm.selected_subagent_models);
            intent.selected_subagent_model_details =
                clone_selected_subagent_model_details(&prewarm.selected_subagent_model_details);
            let parsed = parse_subagent_model_overrides(&prewarm.subagent_model_overrides);
            intent.subagent_model_overrides = parsed.overrides;
            intent.request_context = extract_effective_prewarm_request_context(prewarm);
            intent.mcp_tools_provided = prewarm.mcp_tools.is_some();
            intent.conversation_state = prewarm.conversation_state.clone();
            intent.pre_fetched_blobs = prewarm.pre_fetched_blobs.clone();
            let (mode, source, explicit) = extract_prewarm_mode(Some(prewarm))?;
            intent.mode = mode as i32;
            intent.mode_source = source;
            intent.has_explicit_mode = explicit;
            intent.model_id = {
                let extracted = extract_requested_model_id(message);
                if extracted.is_empty() {
                    "default".to_owned()
                } else {
                    extracted
                }
            };
            intent.thinking_effort = extract_runtime_thinking_effort(message);
            intent.max_mode = extract_requested_max_mode(message);
            intent.model_name = seams.resolve_model_name(message, &intent.model_id);
        }
        "conversation_action" => {
            let Some(ClientMessage::ConversationAction(action)) = message.message.as_ref() else {
                return Err("conversation_action payload is required".to_owned());
            };
            intent.user_message = extract_conversation_action_user_message(action).cloned();
            intent.request_context = extract_conversation_action_request_context(action).cloned();
            intent.starts_run = conversation_action_starts_run(Some(action));
            intent.force_new_turn = intent.starts_run;
            let (mode, source, explicit) = extract_conversation_action_mode(Some(action))?;
            intent.mode = mode as i32;
            intent.mode_source = source;
            intent.has_explicit_mode = explicit;
            match action.action.as_ref() {
                Some(Action::CancelAction(cancel)) => {
                    intent.kind = "cancel".to_owned();
                    intent.cancel_reason = cancel.reason.trim().to_owned();
                }
                _ => {
                    if intent.starts_run || intent.has_explicit_mode {
                        if let Some(snapshot) = seams.stream_snapshot(&intent.request_id) {
                            intent.conversation_id = snapshot.conversation_id.trim().to_owned();
                            intent.model_id = snapshot.model_id.trim().to_owned();
                            intent.model_name = snapshot.model_name.trim().to_owned();
                            intent.thinking_effort = snapshot.thinking_effort.trim().to_owned();
                            intent.max_mode = snapshot.max_mode;
                            intent.requested_context_window_tokens =
                                snapshot.requested_context_window_tokens;
                            intent.subagent_model_overrides =
                                clone_subagent_model_overrides(&snapshot.subagent_model_overrides);
                            intent.selected_subagent_models =
                                clone_selected_subagent_models(&snapshot.selected_subagent_models);
                            intent.selected_subagent_model_details =
                                clone_selected_subagent_model_details(
                                    &snapshot.selected_subagent_model_details,
                                );
                            if !intent.has_explicit_mode && snapshot.mode != 0 {
                                intent.mode = snapshot.mode;
                            }
                            intent.subagent_type_name =
                                snapshot.checkpoint_subagent_type_name.trim().to_owned();
                        }
                        if intent.conversation_id.trim().is_empty() {
                            return Err(
                                "conversation_action requires active request context".to_owned()
                            );
                        }
                    }
                    if intent.starts_run {
                        intent.kind = "run".to_owned();
                        if intent.model_id.is_empty() {
                            intent.model_id = "default".to_owned();
                        }
                    } else {
                        intent.kind = "metadata".to_owned();
                    }
                }
            }
        }
        "exec_client_message" => {
            intent.kind = "exec_result".to_owned();
            if let Some(ClientMessage::ExecClientMessage(exec)) = message.message.as_ref() {
                intent.exec_client_message = Some(exec.clone());
            }
        }
        "exec_client_control_message" => {
            intent.kind = "exec_control".to_owned();
            if let Some(ClientMessage::ExecClientControlMessage(exec)) = message.message.as_ref() {
                intent.exec_client_control_message = Some(exec.clone());
            }
        }
        "interaction_response" => {
            intent.kind = "interaction_result".to_owned();
            if let Some(ClientMessage::InteractionResponse(response)) = message.message.as_ref() {
                intent.interaction_response = Some(response.clone());
            }
        }
        "kv_client_message" => {
            intent.kind = "kv_result".to_owned();
            if let Some(ClientMessage::KvClientMessage(kv)) = message.message.as_ref() {
                intent.kv_client_message = Some(kv.clone());
            }
        }
        "client_heartbeat" => {
            intent.kind = "metadata".to_owned();
        }
        other => {
            return Err(format!("unsupported client message kind: {other}"));
        }
    }
    finish_decode(intent, message)
}

fn finish_decode(
    mut intent: InboundIntent,
    message: &AgentClientMessage,
) -> Result<InboundIntent, String> {
    intent.manual_compaction =
        resolve_inbound_manual_compaction(message, intent.user_message.as_ref());
    Ok(intent)
}

/// Whether the mode is the unspecified wire value — `mode` fields are
/// `i32` here because Go copies them as enum values.
pub fn mode_is_unspecified(mode: i32) -> bool {
    mode == AgentMode::Unspecified as i32
}
