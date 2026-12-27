//! Subagents: a `Task` that ran to an end or went to the background, waiting
//! for one, and moving one there.

use cursor_proto::agent::v1 as agent;

use agent::subagent_result::Result as Outcome;

use super::super::args::{self, Args};
use super::super::task::readonly;
use super::Card;

fn kind(name: &str) -> agent::SubagentType {
    use agent::subagent_type::Type;

    let kind = match name {
        "explore" => Type::Explore(Default::default()),
        "browser-use" | "browserUse" => Type::BrowserUse(Default::default()),
        "shell" => Type::Shell(Default::default()),
        "" => Type::Unspecified(Default::default()),
        name => Type::Custom(agent::SubagentTypeCustom { name: name.into() }),
    };
    agent::SubagentType { r#type: Some(kind) }
}

fn in_background(success: &agent::SubagentSuccess) -> bool {
    success.background_reason != 0
        || !success
            .transcript_path
            .as_deref()
            .unwrap_or_default()
            .trim()
            .is_empty()
}

fn reply(success: &agent::SubagentSuccess) -> &str {
    success.final_message.as_deref().unwrap_or_default().trim()
}

fn summary(result: Option<&agent::SubagentResult>) -> String {
    match result.map(|r| r.result.as_ref()) {
        None => "subagent result missing".into(),
        Some(Some(Outcome::Success(s))) if !reply(s).is_empty() => reply(s).into(),
        Some(Some(Outcome::Success(s))) if in_background(s) => {
            let reason = agent::SubagentBackgroundReason::try_from(s.background_reason)
                .map_or_else(
                    |_| s.background_reason.to_string(),
                    |reason| reason.as_str_name().to_string(),
                );
            format!(
                "subagent running in background agent_id={} reason={reason} transcript_path={}",
                s.agent_id.trim(),
                s.transcript_path.as_deref().unwrap_or_default().trim()
            )
        }
        Some(Some(Outcome::Success(_))) => "subagent returned empty response".into(),
        Some(Some(Outcome::Error(e))) => e.error.clone(),
        Some(None) => "unknown subagent result".into(),
    }
}

fn task_result(result: Option<&agent::SubagentResult>) -> agent::TaskResult {
    use agent::task_result::Result as Task;

    let failed = |error: &str| {
        Task::Error(agent::TaskError {
            error: error.into(),
        })
    };
    let result = match result.map(|r| r.result.as_ref()) {
        None => failed("subagent result missing"),
        Some(Some(Outcome::Success(s))) if !reply(s).is_empty() => {
            Task::Success(agent::TaskSuccess {
                conversation_steps: vec![agent::ConversationStep {
                    message: Some(agent::conversation_step::Message::AssistantMessage(
                        agent::AssistantMessage {
                            text: reply(s).into(),
                            ..Default::default()
                        },
                    )),
                }],
                agent_id: (!s.agent_id.trim().is_empty()).then(|| s.agent_id.trim().into()),
                ..Default::default()
            })
        }
        Some(Some(Outcome::Success(s))) if in_background(s) => {
            let optional = |text: &str| (!text.trim().is_empty()).then(|| text.trim().to_string());
            Task::Success(agent::TaskSuccess {
                agent_id: optional(&s.agent_id),
                is_background: true,
                background_reason: s.background_reason,
                transcript_path: optional(s.transcript_path.as_deref().unwrap_or_default()),
                ..Default::default()
            })
        }
        Some(Some(Outcome::Success(_))) => failed("subagent returned empty response"),
        Some(Some(Outcome::Error(e))) => failed(&e.error),
        Some(None) => failed("unknown subagent result"),
    };
    agent::TaskResult {
        result: Some(result),
    }
}

pub(super) fn finished(
    args: &Args,
    tool_call_id: &str,
    result: Option<&agent::SubagentResult>,
) -> (String, Card) {
    let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
    let optional = |text: String| (!text.is_empty()).then_some(text);
    // The client finds the card by this, so it stays tied to the parent call
    // whatever identifier the subagent reports.
    let agent_id = match tool_call_id.trim() {
        "" => optional(text(&["agentId", "agent_id"])),
        id => Some(format!("local-delegation:{id}")),
    };
    let mode = if readonly(args).unwrap_or(false) {
        agent::TaskMode::Plan
    } else {
        agent::TaskMode::Agent
    };
    let call = agent::TaskToolCall {
        args: Some(agent::TaskArgs {
            description: text(&["description"]),
            prompt: text(&["prompt"]),
            subagent_type: Some(kind(&text(&["subagent_type", "subagentType"]))),
            model: optional(text(&["model"])),
            resume: optional(text(&["resume"])),
            agent_id,
            attachments: args::strings(args, &["attachments"]),
            mode: mode.into(),
            ..Default::default()
        }),
        result: Some(task_result(result)),
        ..Default::default()
    };
    (summary(result), Card::TaskToolCall(call))
}

/// The answer to waiting on a subagent, and whether the wait is over.
pub(super) fn awaited(result: &agent::SubagentAwaitResult) -> (String, bool) {
    use agent::subagent_await_result::Result as Wait;

    match &result.result {
        Some(Wait::StillRunning(r)) => (
            format!("subagent still running agent_id={}", r.agent_id.trim()),
            false,
        ),
        Some(Wait::Complete(c)) => {
            let text = match c.final_message.as_deref().unwrap_or_default().trim() {
                "" => format!("subagent completed agent_id={}", c.agent_id.trim()),
                message => message.into(),
            };
            (text, true)
        }
        Some(Wait::NotFound(n)) => (
            format!("subagent not found agent_id={}", n.agent_id.trim()),
            true,
        ),
        Some(Wait::Error(e)) => {
            let text = match e.error.trim() {
                "" => "subagent await failed",
                error => error,
            };
            (text.into(), true)
        }
        None => ("unknown subagent await result".into(), true),
    }
}

/// What a finished wait says in the terms of a `Task` result; nothing while
/// the subagent is still running.
pub fn await_outcome(result: &agent::SubagentAwaitResult) -> Option<agent::SubagentResult> {
    use agent::subagent_await_result::Result as Wait;

    let failed = |agent_id: Option<String>, error: &str| {
        Outcome::Error(agent::SubagentError {
            agent_id,
            error: error.into(),
        })
    };
    let result = match result.result.as_ref()? {
        Wait::StillRunning(_) => return None,
        Wait::Complete(c) => Outcome::Success(agent::SubagentSuccess {
            agent_id: c.agent_id.clone(),
            final_message: c.final_message.clone().filter(|m| !m.is_empty()),
            transcript_path: c.transcript_path.clone(),
            ..Default::default()
        }),
        Wait::NotFound(n) => failed(Some(n.agent_id.clone()), "subagent not found"),
        Wait::Error(e) => failed(Some(e.agent_id.clone().unwrap_or_default()), &e.error),
    };
    Some(agent::SubagentResult {
        result: Some(result),
    })
}

pub(super) fn moved_to_background(result: &agent::ForceBackgroundSubagentResult) -> String {
    use agent::ForceBackgroundSubagentStatus as Status;

    match Status::try_from(result.status) {
        Ok(Status::Accepted) => "subagent moved to background",
        Ok(Status::NotFound) => "force background subagent failed: subagent not found",
        _ => "force background subagent completed with no result",
    }
    .into()
}
