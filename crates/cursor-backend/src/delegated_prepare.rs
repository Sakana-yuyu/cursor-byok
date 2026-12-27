//! What a delegated worker is given before its first model call: its own
//! conversation, the prompt compiled from it, and the tools it may use (Go
//! `localDelegatedAgentAdapter.Execute`, up to the loop).

use std::collections::{HashMap, HashSet};

use cursor_proto::agent::v1::AgentMode;

use crate::delegated_child::{Origin, build_child_conversation};
use crate::delegated_loop::{PrepareStage, Prepared};
use crate::delegated_pass::Identity;
use crate::delegated_tools::filter_tools;
use crate::history::ConversationFile;
use crate::mcp_routing::tool_name_set;
use crate::model::types::Message;
use crate::prompt_guard::truncate;

/// Characters one compiled message may keep.
pub const COMPILED_MESSAGE_CHARS: usize = 120_000;

/// A conversation compiled for the model.
#[derive(Clone, Debug, Default)]
pub struct Compiled {
    pub messages: Vec<Message>,
    /// Tool descriptors, one JSON text each.
    pub tools: Vec<String>,
    pub stable_message_count: usize,
}

/// Turns a conversation into the messages and tools a model is given.
pub trait Compiler {
    fn compile(
        &self,
        conversation: &ConversationFile,
        mode: AgentMode,
        latest_user_text: &str,
        model_name: &str,
    ) -> Result<Compiled, String>;
}

/// The parts of the task request that preparing reads.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub prompt: String,
    pub model_id: String,
    pub model_name: String,
    pub conversation_id: String,
    pub root_conversation_id: String,
    pub parent_tool_call: String,
    pub subagent_type: String,
    pub mode: Option<AgentMode>,
    pub tool_whitelist: Vec<String>,
}

/// Cuts down the text of every message but the system prompt that is longer
/// than a provider should be sent (Go `guardCompiledConversationForProvider`).
pub fn guard_compiled(mut messages: Vec<Message>) -> Vec<Message> {
    for message in &mut messages {
        if message.role.trim() == "system" {
            continue;
        }
        if !message.content.trim().is_empty() {
            let role = message.role.trim();
            let label = format!(
                "compiled.{}",
                if role.is_empty() { "message" } else { role }
            );
            message.content = truncate(&label, &message.content, COMPILED_MESSAGE_CHARS);
        }
        for part in &mut message.content_parts {
            if part.text.trim().is_empty() {
                continue;
            }
            part.text = truncate("compiled.content_part", &part.text, COMPILED_MESSAGE_CHARS);
        }
    }
    messages
}

/// The worker's conversation and what it is given to start from; the task's
/// own prompt is added by the loop. `parent` is
/// what loading the parent conversation gave: nothing when there is no store
/// or no parent id, an error when loading failed.
pub fn prepare(
    compiler: &dyn Compiler,
    parent: Result<Option<ConversationFile>, String>,
    request: &Request,
    identity: &Identity,
    permissions: &HashMap<String, bool>,
    context_window: u32,
) -> Result<(ConversationFile, Prepared, usize), (PrepareStage, String)> {
    let parent = parent.map_err(|error| {
        (
            PrepareStage::Conversation,
            format!("load delegated parent conversation: {error}"),
        )
    })?;
    let conversation = build_child_conversation(
        parent.as_ref(),
        &Origin {
            conversation_id: &request.conversation_id,
            root_conversation_id: &request.root_conversation_id,
            parent_tool_call: &request.parent_tool_call,
            subagent_type: &request.subagent_type,
        },
        identity,
        context_window,
    );
    let mode = match request.mode {
        None | Some(AgentMode::Unspecified) => AgentMode::Agent,
        Some(mode) => mode,
    };
    let compiled = compiler
        .compile(
            &conversation,
            mode,
            request.prompt.trim(),
            request.model_name.trim(),
        )
        .map_err(|error| (PrepareStage::Compile, error))?;
    let messages = guard_compiled(compiled.messages);
    let mcp_names: HashSet<String> = tool_name_set(&conversation)
        .map_err(|error| (PrepareStage::McpDiscovery, error))?
        .into_iter()
        .collect();
    let tools = filter_tools(
        &compiled.tools,
        permissions,
        &mcp_names,
        &request.tool_whitelist,
    )
    .map_err(|error| (PrepareStage::ToolFiltering, error))?;
    Ok((
        conversation,
        Prepared { messages, tools },
        compiled.stable_message_count,
    ))
}
