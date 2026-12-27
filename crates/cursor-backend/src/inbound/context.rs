//! The request context a turn starts with: what the action carries, plus the
//! skills and MCP setup sent at the top of the request.

use cursor_proto::agent::v1::{
    AgentRunRequest, ConversationAction, McpFileSystemOptions, McpTools, PrewarmRequest,
    RequestContext, SkillOptions, conversation_action::Action,
};
use prost::Message as _;

pub(super) fn of_action(action: &ConversationAction) -> Option<&RequestContext> {
    match action.action.as_ref()? {
        Action::UserMessageAction(action) => action.request_context.as_ref(),
        Action::ResumeAction(action) => action.request_context.as_ref(),
        Action::StartPlanAction(action) => action.request_context.as_ref(),
        Action::ExecutePlanAction(action) => action.request_context.as_ref(),
        _ => None,
    }
}

pub(super) fn for_run(run: &AgentRunRequest) -> Option<RequestContext> {
    merge(
        run.action.as_ref().and_then(of_action).cloned(),
        run.skill_options.as_ref(),
        run.mcp_tools.as_ref(),
        run.mcp_file_system_options.as_ref(),
    )
}

pub(super) fn for_prewarm(prewarm: &PrewarmRequest) -> Option<RequestContext> {
    merge(
        None,
        None,
        prewarm.mcp_tools.as_ref(),
        prewarm.mcp_file_system_options.as_ref(),
    )
}

/// What the top of the request says replaces what the action's context says.
fn merge(
    base: Option<RequestContext>,
    skills: Option<&SkillOptions>,
    tools: Option<&McpTools>,
    file_system: Option<&McpFileSystemOptions>,
) -> Option<RequestContext> {
    let mut merged = base.unwrap_or_default();
    if let Some(skills) = skills {
        merged.skill_options = Some(skills.clone());
    }
    if let Some(tools) = tools {
        merged.tools = tools.mcp_tools.clone();
    }
    if let Some(file_system) = file_system {
        merged.mcp_file_system_options = Some(file_system.clone());
    }
    (merged.encoded_len() > 0).then_some(merged)
}
