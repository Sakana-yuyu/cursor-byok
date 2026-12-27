//! The messages the backend sends the client in the legacy stream
//! (Go `events.go`), and the checkpoint trimmed to what one message may
//! carry.

use cursor_proto::agent::v1::{
    self as agent, AgentServerMessage, ConversationStateStructure, InteractionUpdate,
    agent_server_message::Message as Server, interaction_update::Message as Update,
};
use prost::Message as _;

/// The largest checkpoint sent in one message.
pub const MAX_CHECKPOINT_WIRE_BYTES: usize = 512 * 1024;

fn interaction(message: Update) -> AgentServerMessage {
    AgentServerMessage {
        message: Some(Server::InteractionUpdate(InteractionUpdate {
            message: Some(message),
            ..Default::default()
        })),
        ..Default::default()
    }
}

pub fn heartbeat() -> AgentServerMessage {
    interaction(Update::Heartbeat(agent::HeartbeatUpdate {}))
}

pub fn text_delta(text: &str) -> AgentServerMessage {
    interaction(Update::TextDelta(agent::TextDeltaUpdate {
        text: text.into(),
        ..Default::default()
    }))
}

pub fn thinking_delta(text: &str, style: i32) -> AgentServerMessage {
    interaction(Update::ThinkingDelta(agent::ThinkingDeltaUpdate {
        text: text.into(),
        thinking_style: Some(style),
    }))
}

/// A Task call's progress, shown on the sub-agent's own composer.
pub fn task_tool_call_delta(
    call_id: &str,
    model_call_id: &str,
    inner: InteractionUpdate,
) -> AgentServerMessage {
    tool_call_delta(
        call_id,
        model_call_id,
        agent::ToolCallDelta {
            delta: Some(agent::tool_call_delta::Delta::TaskToolCallDelta(Box::new(
                agent::TaskToolCallDelta {
                    interaction_update: Some(Box::new(inner)),
                },
            ))),
        },
    )
}

pub fn thinking_delta_interaction(text: &str, style: i32) -> InteractionUpdate {
    InteractionUpdate {
        message: Some(Update::ThinkingDelta(agent::ThinkingDeltaUpdate {
            text: text.into(),
            thinking_style: Some(style),
        })),
        ..Default::default()
    }
}

pub fn text_delta_interaction(text: &str) -> InteractionUpdate {
    InteractionUpdate {
        message: Some(Update::TextDelta(agent::TextDeltaUpdate {
            text: text.into(),
            ..Default::default()
        })),
        ..Default::default()
    }
}

pub fn thinking_completed(duration_ms: i32) -> AgentServerMessage {
    interaction(Update::ThinkingCompleted(agent::ThinkingCompletedUpdate {
        thinking_duration_ms: duration_ms,
        ..Default::default()
    }))
}

pub fn summary_started() -> AgentServerMessage {
    interaction(Update::SummaryStarted(agent::SummaryStartedUpdate {}))
}

pub fn summary(text: &str) -> AgentServerMessage {
    interaction(Update::Summary(agent::SummaryUpdate {
        summary: text.trim().into(),
    }))
}

/// The client reads field 1 of this as the request to look the note up by.
pub fn summary_completed(request_id: &str) -> AgentServerMessage {
    let id = request_id.trim();
    interaction(Update::SummaryCompleted(agent::SummaryCompletedUpdate {
        hook_message: (!id.is_empty()).then(|| id.to_owned()),
        ..Default::default()
    }))
}

pub fn tool_call_started(
    call_id: &str,
    model_call_id: &str,
    tool_call: Option<agent::ToolCall>,
) -> AgentServerMessage {
    interaction(Update::ToolCallStarted(agent::ToolCallStartedUpdate {
        call_id: call_id.into(),
        tool_call,
        model_call_id: model_call_id.into(),
    }))
}

pub fn partial_tool_call(
    call_id: &str,
    model_call_id: &str,
    tool_call: Option<agent::ToolCall>,
    args_text_delta: &str,
) -> AgentServerMessage {
    interaction(Update::PartialToolCall(agent::PartialToolCallUpdate {
        call_id: call_id.into(),
        tool_call,
        args_text_delta: args_text_delta.into(),
        model_call_id: model_call_id.into(),
    }))
}

pub fn tool_call_delta(
    call_id: &str,
    model_call_id: &str,
    delta: agent::ToolCallDelta,
) -> AgentServerMessage {
    interaction(Update::ToolCallDelta(Box::new(
        agent::ToolCallDeltaUpdate {
            call_id: call_id.into(),
            tool_call_delta: Some(Box::new(delta)),
            model_call_id: model_call_id.into(),
        },
    )))
}

pub fn tool_call_completed(
    call_id: &str,
    model_call_id: &str,
    tool_call: Option<agent::ToolCall>,
) -> AgentServerMessage {
    interaction(Update::ToolCallCompleted(agent::ToolCallCompletedUpdate {
        call_id: call_id.into(),
        tool_call,
        model_call_id: model_call_id.into(),
    }))
}

pub fn shell_output_delta(delta: agent::ShellOutputDeltaUpdate) -> AgentServerMessage {
    interaction(Update::ShellOutputDelta(delta))
}

/// A shell's output as the terminal bubble shows it; nothing for an empty
/// piece or an event that is not output.
pub fn shell_tool_call_delta(
    call_id: &str,
    model_call_id: &str,
    output: &agent::ShellOutputDeltaUpdate,
) -> Option<AgentServerMessage> {
    use agent::shell_output_delta_update::Event;
    use agent::shell_tool_call_delta::Delta;
    let delta = match output.event.as_ref()? {
        Event::Stdout(out) if !out.data.is_empty() => {
            Delta::Stdout(agent::ShellToolCallStdoutDelta {
                content: out.data.clone(),
            })
        }
        Event::Stderr(err) if !err.data.is_empty() => {
            Delta::Stderr(agent::ShellToolCallStderrDelta {
                content: err.data.clone(),
            })
        }
        _ => return None,
    };
    Some(tool_call_delta(
        call_id,
        model_call_id,
        agent::ToolCallDelta {
            delta: Some(agent::tool_call_delta::Delta::ShellToolCallDelta(
                agent::ShellToolCallDelta { delta: Some(delta) },
            )),
        },
    ))
}

pub fn turn_ended(
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
) -> AgentServerMessage {
    interaction(Update::TurnEnded(agent::TurnEndedUpdate {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(cache_read),
        cache_write_tokens: Some(cache_write),
        ..Default::default()
    }))
}

pub fn exec_abort(message_id: u32) -> AgentServerMessage {
    AgentServerMessage {
        message: Some(Server::ExecServerControlMessage(
            agent::ExecServerControlMessage {
                message: Some(agent::exec_server_control_message::Message::Abort(
                    agent::ExecServerAbort { id: message_id },
                )),
            },
        )),
        ..Default::default()
    }
}

pub fn set_checkpoint_blob(id: u32, blob_id: &[u8], blob_data: &[u8]) -> AgentServerMessage {
    AgentServerMessage {
        message: Some(Server::KvServerMessage(agent::KvServerMessage {
            id,
            message: Some(agent::kv_server_message::Message::SetBlobArgs(
                agent::SetBlobArgs {
                    blob_id: blob_id.to_vec(),
                    blob_data: blob_data.to_vec(),
                },
            )),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// The checkpoint as it goes to the client: a token limit if none was set,
/// no timings, and small enough for one message.
pub fn checkpoint(state: Option<&ConversationStateStructure>) -> AgentServerMessage {
    let mut state = state.cloned().unwrap_or_default();
    let details = state.token_details.get_or_insert_with(Default::default);
    if details.max_tokens == 0 {
        details.max_tokens = crate::compaction_summary::PROJECTED_CONVERSATION_MAX_TOKENS as _;
    }
    state.turn_timings = Vec::new();
    trim_checkpoint_for_wire(&mut state, MAX_CHECKPOINT_WIRE_BYTES);
    AgentServerMessage {
        message: Some(Server::ConversationCheckpointUpdate(state)),
        ..Default::default()
    }
}

/// Cut `state` down to `max_bytes`, dropping what replay needs but the live
/// view does not first, then the oldest blobs and turns.
pub fn trim_checkpoint_for_wire(state: &mut ConversationStateStructure, max_bytes: usize) {
    if max_bytes == 0 || state.encoded_len() <= max_bytes {
        return;
    }
    state.file_states = Default::default();
    state.file_states_v2 = Default::default();
    state.read_paths = Default::default();
    state.communicate_update_history = Default::default();
    state.tracked_git_repo_branches = Default::default();
    state.subagent_states = Default::default();
    state.subagent_threads = Default::default();
    state.summary_archives = Default::default();
    while state.encoded_len() > max_bytes && !state.root_prompt_messages_json.is_empty() {
        state.root_prompt_messages_json.remove(0);
    }
    while state.encoded_len() > max_bytes && !state.turns.is_empty() {
        state.turns.remove(0);
    }
    if state.encoded_len() > max_bytes {
        state.root_prompt_messages_json = Default::default();
    }
    if state.encoded_len() > max_bytes {
        state.turns = Default::default();
    }
    if state.encoded_len() > max_bytes {
        state.summary = Default::default();
        state.summary_archive = Default::default();
        state.plan = Default::default();
        state.plans = Default::default();
        state.todos = Default::default();
    }
}
