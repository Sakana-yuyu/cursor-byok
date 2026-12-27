//! Reading the pieces of an inbound client message (the pure half of Go
//! `backend/forwarder/service_intent.go`): which action a conversation
//! action carries, the user message and request context inside it, and
//! whether the message asks for a manual compaction.

use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, ConversationAction, PrewarmRequest, RequestContext,
    SelectedCursorCommand, UserMessage,
};

use crate::history::ConversationFile;

/// The user message inside a run request's action: a plain message or a
/// plan start (Go `extractUserMessage`).
pub fn extract_user_message(message: &AgentClientMessage) -> Option<&UserMessage> {
    let ClientMessage::RunRequest(run_request) = message.message.as_ref()? else {
        return None;
    };
    let action = run_request.action.as_ref()?.action.as_ref()?;
    match action {
        Action::UserMessageAction(item) => item.user_message.as_ref(),
        Action::StartPlanAction(item) => item.user_message.as_ref(),
        _ => None,
    }
}

/// The request context inside a run request's action — every action kind
/// that carries one (Go `extractRequestContext`).
pub fn extract_request_context(message: &AgentClientMessage) -> Option<&RequestContext> {
    let ClientMessage::RunRequest(run_request) = message.message.as_ref()? else {
        return None;
    };
    let action = run_request.action.as_ref()?.action.as_ref()?;
    Some(match action {
        Action::UserMessageAction(item) => item.request_context.as_ref()?,
        Action::ResumeAction(item) => item.request_context.as_ref()?,
        Action::StartPlanAction(item) => item.request_context.as_ref()?,
        Action::ExecutePlanAction(item) => item.request_context.as_ref()?,
        _ => return None,
    })
}

/// Go `extractConversationActionUserMessage`.
pub fn extract_conversation_action_user_message(
    action: &ConversationAction,
) -> Option<&UserMessage> {
    match action.action.as_ref()? {
        Action::UserMessageAction(item) => item.user_message.as_ref(),
        Action::StartPlanAction(item) => item.user_message.as_ref(),
        _ => None,
    }
}

/// Go `extractConversationActionRequestContext`.
pub fn extract_conversation_action_request_context(
    action: &ConversationAction,
) -> Option<&RequestContext> {
    Some(match action.action.as_ref()? {
        Action::UserMessageAction(item) => item.request_context.as_ref()?,
        Action::ResumeAction(item) => item.request_context.as_ref()?,
        Action::StartPlanAction(item) => item.request_context.as_ref()?,
        Action::ExecutePlanAction(item) => item.request_context.as_ref()?,
        _ => return None,
    })
}

/// Go `conversationActionIsResume`.
pub fn conversation_action_is_resume(action: Option<&ConversationAction>) -> bool {
    matches!(
        action.and_then(|action| action.action.as_ref()),
        Some(Action::ResumeAction(_))
    )
}

/// Go `conversationActionIsSummarize`.
pub fn conversation_action_is_summarize(action: Option<&ConversationAction>) -> bool {
    matches!(
        action.and_then(|action| action.action.as_ref()),
        Some(Action::SummarizeAction(_))
    )
}

/// The actions that start a run (Go `conversationActionStartsRun`).
pub fn conversation_action_starts_run(action: Option<&ConversationAction>) -> bool {
    matches!(
        action.and_then(|action| action.action.as_ref()),
        Some(Action::UserMessageAction(_))
            | Some(Action::ResumeAction(_))
            | Some(Action::SummarizeAction(_))
            | Some(Action::StartPlanAction(_))
            | Some(Action::ExecutePlanAction(_))
    )
}

/// The conversation action wherever it rides: the direct field first, the
/// run request's otherwise (Go `inboundConversationAction`).
pub fn inbound_conversation_action(message: &AgentClientMessage) -> Option<&ConversationAction> {
    match message.message.as_ref() {
        Some(ClientMessage::ConversationAction(action)) => Some(action),
        Some(ClientMessage::RunRequest(run_request)) => run_request.action.as_ref(),
        _ => None,
    }
}

/// A request context that carries anything at all (Go
/// `requestContextHasPayload`).
pub fn request_context_has_payload(request_context: Option<&RequestContext>) -> bool {
    use prost::Message;
    request_context.is_some_and(|context| context.encoded_len() > 0)
}

/// An empty resume may be ignored when the loop is idle or done — or was
/// never started (Go `emptyResumeCanBeIgnoredForConversation`).
pub fn empty_resume_can_be_ignored_for_conversation(conversation: &ConversationFile) -> bool {
    let status = conversation.current_loop_status.trim();
    let current_request_id = conversation.current_request_id.trim();
    if status.is_empty() {
        return current_request_id.is_empty();
    }
    matches!(status, "completed" | "idle")
}

/// What a `/summarize` instruction parses to: the directive alone means a
/// compaction with no instruction; text after it is the instruction (Go
/// `parseManualCompactionDirective`).
pub fn parse_manual_compaction_directive(latest_user_text: &str) -> Option<String> {
    let trimmed = latest_user_text.trim();
    const DIRECTIVE: &str = "/summarize";
    if trimmed == DIRECTIVE {
        return Some(String::new());
    }
    if let Some(rest) = trimmed.strip_prefix(&format!("{DIRECTIVE} ")) {
        return Some(rest.trim().to_owned());
    }
    None
}

/// A cursor command that asks for a compaction: the glass action by name,
/// or any command whose content is the directive (Go
/// `isCursorSummarizeCommand`).
pub fn is_cursor_summarize_command(command: &SelectedCursorCommand) -> bool {
    if command
        .name
        .trim()
        .eq_ignore_ascii_case("glass-action-summarize")
    {
        return true;
    }
    parse_manual_compaction_directive(&command.content).is_some()
}

/// What an inbound message asks about manual compaction (Go
/// `parseManualCompactionRequest` combined with the summarize action).
/// The instruction is `Some` when a compaction is requested.
pub fn resolve_inbound_manual_compaction(
    message: &AgentClientMessage,
    user_message: Option<&UserMessage>,
) -> Option<String> {
    let mut requested = None;
    if let Some(user_message) = user_message {
        let user_text = user_message.text.trim();
        if let Some(instruction) = parse_manual_compaction_directive(user_text) {
            requested = Some(instruction);
        } else if user_text.is_empty()
            && let Some(selected_context) = user_message.selected_context.as_ref()
        {
            for command in &selected_context.cursor_commands {
                if !is_cursor_summarize_command(command) {
                    continue;
                }
                let instruction =
                    parse_manual_compaction_directive(&command.content).unwrap_or_default();
                requested = Some(instruction);
                break;
            }
        }
    }
    if conversation_action_is_summarize(inbound_conversation_action(message)) && requested.is_none()
    {
        requested = Some(String::new());
    }
    requested
}

/// Where the mode of a run came from (Go `ModeSource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModeSource {
    #[default]
    Unknown,
    UserMessage,
    StartPlanAction,
    ExecutePlanAction,
    ConversationState,
    SwitchModeTool,
}

impl ModeSource {
    /// The wire value of Go's string type.
    pub fn as_str(self) -> &'static str {
        match self {
            ModeSource::Unknown => "",
            ModeSource::UserMessage => "user_message",
            ModeSource::StartPlanAction => "start_plan_action",
            ModeSource::ExecutePlanAction => "execute_plan_action",
            ModeSource::ConversationState => "conversation_state",
            ModeSource::SwitchModeTool => "switch_mode_tool",
        }
    }
}

/// Whether the mode can drive an active turn (Go
/// `isSupportedActiveMode`) — triage and custom cannot.
pub fn is_supported_active_mode(mode: AgentMode) -> bool {
    matches!(
        mode,
        AgentMode::Agent
            | AgentMode::Ask
            | AgentMode::Plan
            | AgentMode::Debug
            | AgentMode::Multitask
    )
}

/// The mode a client explicitly asked for, or the unsupported-mode error
/// Go raises with the enum's proto name and the source (Go
/// `resolveExplicitMode` on top of `validateSupportedActiveMode`).
pub fn resolve_explicit_mode(
    mode: AgentMode,
    source: ModeSource,
) -> Result<(AgentMode, ModeSource, bool), String> {
    if !is_supported_active_mode(mode) {
        return Err(format!(
            "unsupported active mode: {} (source={})",
            mode.as_str_name(),
            source.as_str()
        ));
    }
    Ok((mode, source, true))
}

/// The mode an execute-plan action carries: the explicit execution mode
/// when set, the agent mode otherwise.
fn execute_plan_mode(execution_mode: i32) -> AgentMode {
    let mode = AgentMode::try_from(execution_mode).unwrap_or(AgentMode::Unspecified);
    if mode == AgentMode::Unspecified {
        AgentMode::Agent
    } else {
        mode
    }
}

/// The mode of a run request (Go `extractRunMode`): the plan actions
/// first, the user message's own mode, then the conversation state's,
/// falling back to an implicit agent mode.
pub fn extract_run_mode(
    message: &AgentClientMessage,
) -> Result<(AgentMode, ModeSource, bool), String> {
    use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
    if let Some(ClientMessage::RunRequest(run_request)) = message.message.as_ref()
        && let Some(action) = run_request.action.as_ref()
        && let Some(item) = action.action.as_ref()
    {
        match item {
            Action::StartPlanAction(_) => {
                return resolve_explicit_mode(AgentMode::Plan, ModeSource::StartPlanAction);
            }
            Action::ExecutePlanAction(execute) => {
                return resolve_explicit_mode(
                    execute_plan_mode(execute.execution_mode),
                    ModeSource::ExecutePlanAction,
                );
            }
            _ => {}
        }
    }
    if let Some(user_message) = extract_user_message(message) {
        let mode = AgentMode::try_from(user_message.mode).unwrap_or(AgentMode::Unspecified);
        if mode != AgentMode::Unspecified {
            return resolve_explicit_mode(mode, ModeSource::UserMessage);
        }
    }
    if let Some(ClientMessage::RunRequest(run_request)) = message.message.as_ref()
        && let Some(state) = run_request.conversation_state.as_ref()
    {
        let mode = AgentMode::try_from(state.mode.unwrap_or(0)).unwrap_or(AgentMode::Unspecified);
        if mode != AgentMode::Unspecified {
            return resolve_explicit_mode(mode, ModeSource::ConversationState);
        }
    }
    Ok((AgentMode::Agent, ModeSource::Unknown, false))
}

/// The mode of a prewarm request: only the conversation state carries
/// one (Go `extractPrewarmMode`).
pub fn extract_prewarm_mode(
    request: Option<&PrewarmRequest>,
) -> Result<(AgentMode, ModeSource, bool), String> {
    let Some(request) = request else {
        return Ok((AgentMode::Agent, ModeSource::Unknown, false));
    };
    let Some(state) = request.conversation_state.as_ref() else {
        return Ok((AgentMode::Agent, ModeSource::Unknown, false));
    };
    let mode = AgentMode::try_from(state.mode.unwrap_or(0)).unwrap_or(AgentMode::Unspecified);
    if mode == AgentMode::Unspecified {
        return Ok((AgentMode::Agent, ModeSource::Unknown, false));
    }
    resolve_explicit_mode(mode, ModeSource::ConversationState)
}

/// The mode a conversation action carries (Go
/// `extractConversationActionMode`): plan actions first, then the user
/// message's own mode.
pub fn extract_conversation_action_mode(
    action: Option<&ConversationAction>,
) -> Result<(AgentMode, ModeSource, bool), String> {
    let Some(action) = action else {
        return Ok((AgentMode::Agent, ModeSource::Unknown, false));
    };
    match action.action.as_ref() {
        Some(Action::StartPlanAction(_)) => {
            resolve_explicit_mode(AgentMode::Plan, ModeSource::StartPlanAction)
        }
        Some(Action::ExecutePlanAction(execute)) => resolve_explicit_mode(
            execute_plan_mode(execute.execution_mode),
            ModeSource::ExecutePlanAction,
        ),
        _ => {
            if let Some(user_message) = extract_conversation_action_user_message(action) {
                let mode = AgentMode::try_from(user_message.mode).unwrap_or(AgentMode::Unspecified);
                if mode != AgentMode::Unspecified {
                    return resolve_explicit_mode(mode, ModeSource::UserMessage);
                }
            }
            Ok((AgentMode::Agent, ModeSource::Unknown, false))
        }
    }
}

/// The context a run request effectively carries: the action's context
/// merged with the top-level skill and MCP assets (Go
/// `extractEffectiveRunRequestContext`).
pub fn extract_effective_run_request_context(
    message: &AgentClientMessage,
) -> Option<RequestContext> {
    let Some(ClientMessage::RunRequest(run_request)) = message.message.as_ref() else {
        return None;
    };
    crate::request_context::merge_request_context_assets(
        extract_request_context(message),
        run_request.skill_options.as_ref(),
        run_request.mcp_tools.as_ref(),
        run_request.mcp_file_system_options.as_ref(),
    )
}

/// The context a prewarm request effectively carries: the MCP assets
/// only (Go `extractEffectivePrewarmRequestContext`).
pub fn extract_effective_prewarm_request_context(
    request: &PrewarmRequest,
) -> Option<RequestContext> {
    crate::request_context::merge_request_context_assets(
        None,
        None,
        request.mcp_tools.as_ref(),
        request.mcp_file_system_options.as_ref(),
    )
}
