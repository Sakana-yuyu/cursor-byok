//! Tools that ask the person at the client something: a question, or leave to
//! search, fetch a page, switch mode, file a plan or manage a pull request.
//!
//! Port of `internal/backend/agent/bridge/interaction`. An approved web search
//! or fetch is handed back to the caller, to run with [`web::Web`].

mod decode;
mod results;
pub mod web;

pub use results::{Outcome, WebRequest, apply};

use std::sync::atomic::{AtomicU32, Ordering};

use cursor_proto::agent::v1 as agent;

use agent::interaction_query::Query;
use agent::pr_management_args::Action;

use super::{OpenError, ToolInvocation};

/// What was asked, kept to describe the finished call.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    AskQuestion(agent::AskQuestionArgs),
    CreatePlan(agent::CreatePlanArgs),
    WebSearch(agent::WebSearchArgs),
    WebFetch(agent::WebFetchArgs),
    SwitchMode(agent::SwitchModeArgs),
    PrManagement(agent::PrManagementArgs),
}

/// A question the client has not answered yet.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingInteraction {
    pub message_id: u32,
    pub tool_call_id: String,
    pub request: Request,
    /// The pass of the turn it was opened in (Go `ProviderPass`).
    pub provider_pass: i32,
    pub model_call_id: String,
    /// The arguments as the provider sent them, for the result entry.
    pub args_json: String,
    pub reasoning_content: String,
    /// What the question is, as Go's `InteractionKind` names it.
    pub kind: String,
}

impl PendingInteraction {
    /// The name the answer is selected by (Go keys pending interactions by
    /// the decimal message id).
    pub fn interaction_id(&self) -> String {
        format!("{}", self.message_id)
    }
}

#[derive(Debug, Default)]
pub struct InteractionBridge {
    message_id: AtomicU32,
}

impl InteractionBridge {
    /// Never zero, which the client reads as unset.
    fn next_id(&self) -> u32 {
        loop {
            let id = self
                .message_id
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            if id != 0 {
                return id;
            }
        }
    }

    /// The query to send the client for a tool call. Unlike the exec tools,
    /// these are named exactly.
    pub fn open(
        &self,
        call: &ToolInvocation,
    ) -> Result<(agent::AgentServerMessage, PendingInteraction), OpenError> {
        let raw = call.arguments.as_str();
        let id = call.call_id.clone();
        let invalid = |tool| move |reason| OpenError::Arguments { tool, reason };
        let request = match call.name.as_str() {
            "AskQuestion" => {
                Request::AskQuestion(decode::question(raw).map_err(invalid("AskQuestion"))?)
            }
            "CreatePlan" => Request::CreatePlan(decode::plan(raw).map_err(invalid("CreatePlan"))?),
            "WebSearch" => Request::WebSearch(agent::WebSearchArgs {
                search_term: decode::search_term(raw).map_err(invalid("WebSearch"))?,
                tool_call_id: id.clone(),
            }),
            "WebFetch" => Request::WebFetch(agent::WebFetchArgs {
                url: decode::url(raw).map_err(invalid("WebFetch"))?,
                tool_call_id: id.clone(),
            }),
            "SwitchMode" => {
                let mut args = decode::switch_mode(raw).map_err(invalid("SwitchMode"))?;
                let target = args.target_mode_id.trim();
                if !["agent", "ask", "plan"].contains(&target.to_lowercase().as_str()) {
                    return Err(OpenError::Rejected(format!(
                        "unsupported target mode id: {target:?}"
                    )));
                }
                args.tool_call_id = id.clone();
                Request::SwitchMode(args)
            }
            "CreatePr" | "UpdatePr" => {
                let action = if call.name == "CreatePr" {
                    decode::create_pr(raw)
                } else {
                    decode::update_pr(raw)
                };
                let action = action.map_err(invalid("PR management"))?;
                if matches!(&action, Action::CreatePr(create) if create.title.is_empty()) {
                    return Err(OpenError::Missing("CreatePr title is required"));
                }
                Request::PrManagement(agent::PrManagementArgs {
                    action: Some(action),
                    tool_call_id: id.clone(),
                })
            }
            _ => return Err(OpenError::Unsupported(call.name.clone())),
        };

        let tool_call_id = id.clone();
        let query = match request.clone() {
            Request::AskQuestion(args) => {
                Query::AskQuestionInteractionQuery(agent::AskQuestionInteractionQuery {
                    args: Some(args),
                    tool_call_id,
                })
            }
            Request::CreatePlan(args) => {
                Query::CreatePlanRequestQuery(agent::CreatePlanRequestQuery {
                    args: Some(args),
                    tool_call_id,
                })
            }
            Request::WebSearch(args) => {
                Query::WebSearchRequestQuery(agent::WebSearchRequestQuery { args: Some(args) })
            }
            Request::WebFetch(args) => Query::WebFetchRequestQuery(agent::WebFetchRequestQuery {
                args: Some(args),
                ..Default::default()
            }),
            Request::SwitchMode(args) => {
                Query::SwitchModeRequestQuery(agent::SwitchModeRequestQuery { args: Some(args) })
            }
            Request::PrManagement(args) => {
                Query::PrManagementRequestQuery(agent::PrManagementRequestQuery {
                    args: Some(args),
                })
            }
        };
        let message_id = self.next_id();
        let server = agent::AgentServerMessage {
            message: Some(agent::agent_server_message::Message::InteractionQuery(
                agent::InteractionQuery {
                    id: message_id,
                    query: Some(query),
                },
            )),
            ..Default::default()
        };
        let kind = match &request {
            Request::AskQuestion(_) => "ask_question",
            Request::CreatePlan(_) => "create_plan",
            Request::WebSearch(_) => "web_search",
            Request::WebFetch(_) => "web_fetch",
            Request::SwitchMode(_) => "switch_mode",
            Request::PrManagement(_) => "pr_management",
        };
        let pending = PendingInteraction {
            message_id,
            tool_call_id: id,
            request,
            provider_pass: 0,
            model_call_id: String::new(),
            args_json: String::new(),
            reasoning_content: String::new(),
            kind: kind.into(),
        };
        Ok((server, pending))
    }
}
