//! Turns the client's answer into what the model reads and what the chat shows.

use cursor_proto::agent::v1 as agent;

use agent::interaction_response::Result as Answer;
use agent::tool_call::Tool;

use super::{PendingInteraction, Request};

/// A web request the person approved, still to be made.
#[derive(Debug, Clone, PartialEq)]
pub enum WebRequest {
    Search(agent::WebSearchArgs),
    Fetch(agent::WebFetchArgs),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The tool is done: the result as the model reads it, and the call for
    /// the client to display.
    Done {
        payload: String,
        call: Box<agent::ToolCall>,
    },
    /// The tool has its leave and the caller is to do the work.
    Approved(WebRequest),
}

const EMPTY_PLAN_URI: &str = "create plan failed: Cursor returned success with empty planUri";

fn done(payload: String, tool: Tool) -> Outcome {
    Outcome::Done {
        payload,
        call: Box::new(agent::ToolCall {
            tool: Some(tool),
            ..Default::default()
        }),
    }
}

fn question(result: Option<&agent::AskQuestionResult>) -> String {
    use agent::ask_question_result::Result as In;
    let Some(result) = result else {
        return "ask question response missing".into();
    };
    match &result.result {
        Some(In::Success(s)) if s.answers.is_empty() => "ask question success".into(),
        Some(In::Success(s)) => format!("ask question answers={}", s.answers.len()),
        Some(In::Error(e)) => e.error_message.clone(),
        Some(In::Rejected(r)) => r.reason.clone(),
        Some(In::Async(_)) => "ask question async accepted".into(),
        None => "unknown ask question response".into(),
    }
}

/// A success without the plan's address is a failure in disguise.
fn plan(result: Option<agent::CreatePlanResult>) -> (String, Option<agent::CreatePlanResult>) {
    use agent::create_plan_result::Result as In;
    let Some(mut result) = result else {
        return ("create plan response missing".into(), None);
    };
    if matches!(result.result, Some(In::Success(_))) && result.plan_uri.trim().is_empty() {
        result = agent::CreatePlanResult {
            result: Some(In::Error(agent::CreatePlanError {
                error: EMPTY_PLAN_URI.into(),
            })),
            ..Default::default()
        };
    }
    let payload = match &result.result {
        Some(In::Success(_)) => format!("create plan success uri={}", result.plan_uri),
        Some(In::Error(e)) => e.error.clone(),
        None => "unknown create plan response".into(),
    };
    (payload, Some(result))
}

/// Refused or unanswered; `Ok` is leave to go ahead.
fn web_search(
    response: Option<&agent::WebSearchRequestResponse>,
) -> Result<(), (String, agent::web_search_result::Result)> {
    use agent::web_search_request_response::Result as In;
    use agent::web_search_result::Result as Out;
    let failed = |error: &str| {
        let result = Out::Error(agent::WebSearchError {
            error: error.into(),
        });
        Err((error.to_string(), result))
    };
    let Some(response) = response else {
        return failed("web search response missing");
    };
    match &response.result {
        Some(In::Approved(_)) => Ok(()),
        Some(In::Rejected(r)) => Err((
            r.reason.clone(),
            Out::Rejected(agent::WebSearchRejected {
                reason: r.reason.clone(),
            }),
        )),
        None => failed("unknown web search response"),
    }
}

/// As [`web_search`].
fn web_fetch(
    response: Option<&agent::WebFetchRequestResponse>,
    url: &str,
) -> Result<(), (String, agent::web_fetch_result::Result)> {
    use agent::web_fetch_request_response::Result as In;
    use agent::web_fetch_result::Result as Out;
    let failed = |error: &str| {
        let result = Out::Error(agent::WebFetchError {
            url: url.into(),
            error: error.into(),
        });
        Err((error.to_string(), result))
    };
    let Some(response) = response else {
        return failed("web fetch response missing");
    };
    match &response.result {
        Some(In::Approved(_)) => Ok(()),
        Some(In::Rejected(r)) => Err((
            r.reason.clone(),
            Out::Rejected(agent::WebFetchRejected {
                reason: r.reason.clone(),
            }),
        )),
        None => failed("unknown web fetch response"),
    }
}

fn switch_mode(
    response: Option<&agent::SwitchModeRequestResponse>,
    target: &str,
) -> (String, agent::switch_mode_result::Result) {
    use agent::switch_mode_request_response::Result as In;
    use agent::switch_mode_result::Result as Out;
    let failed = |error: &str| {
        let result = Out::Error(agent::SwitchModeError {
            error: error.into(),
        });
        (error.to_string(), result)
    };
    let Some(response) = response else {
        return failed("switch mode response missing");
    };
    match &response.result {
        Some(In::Approved(_)) => {
            let target = target.trim().to_lowercase();
            (
                format!("switch mode success to={target}"),
                Out::Success(agent::SwitchModeSuccess {
                    from_mode_id: "unknown".into(),
                    to_mode_id: target,
                }),
            )
        }
        Some(In::Rejected(r)) => (
            r.reason.clone(),
            Out::Rejected(agent::SwitchModeRejected {
                reason: r.reason.clone(),
            }),
        ),
        None => failed("unknown switch mode response"),
    }
}

fn pull_request(result: Option<&agent::PrManagementResult>) -> String {
    use agent::pr_management_result::Result as In;
    let Some(result) = result else {
        return String::new();
    };
    let noted = |text: String, note: &str, before: &str, after: &str| match note.trim() {
        "" => text,
        note => format!("{text}{before}{note}{after}"),
    };
    match &result.result {
        Some(In::Success(s)) => noted(
            format!("PR {} created: {}", s.pr_number, s.pr_url.trim()),
            &s.message,
            " (",
            ")",
        ),
        Some(In::Registered(r)) => noted(
            format!("PR registered: {}", r.title.trim()),
            &r.message,
            " — ",
            "",
        ),
        Some(In::NeedsConfirmation(n)) => {
            let mut text = n.message.trim().to_string();
            let found = n.discovered_pr_url.trim();
            if !found.is_empty() {
                let title = n.discovered_pr_title.trim();
                let number = n.discovered_pr_number;
                text.push_str(&format!(" (existing PR: {title} #{number} {found})"));
            }
            text
        }
        Some(In::Rejected(r)) => format!("PR rejected: {}", r.reason.trim()),
        Some(In::Error(e)) => format!("PR management error: {}", e.error.trim()),
        _ => "PR management completed with no result".into(),
    }
}

/// An answer of another kind than was asked for counts as none.
pub fn apply(response: &agent::InteractionResponse, pending: &PendingInteraction) -> Outcome {
    // The answer of the named kind, if that is what came back.
    macro_rules! answered {
        ($variant:ident) => {
            match &response.result {
                Some(Answer::$variant(answer)) => Some(answer),
                _ => None,
            }
        };
    }
    match &pending.request {
        Request::AskQuestion(args) => {
            let result = answered!(AskQuestionInteractionResponse).and_then(|r| r.result.clone());
            done(
                question(result.as_ref()),
                Tool::AskQuestionToolCall(agent::AskQuestionToolCall {
                    args: Some(args.clone()),
                    result,
                }),
            )
        }
        Request::CreatePlan(args) => {
            let answer = answered!(CreatePlanRequestResponse).and_then(|r| r.result.clone());
            let (payload, result) = plan(answer);
            done(
                payload,
                Tool::CreatePlanToolCall(agent::CreatePlanToolCall {
                    args: Some(args.clone()),
                    result,
                }),
            )
        }
        Request::WebSearch(args) => match web_search(answered!(WebSearchRequestResponse)) {
            Ok(()) => Outcome::Approved(WebRequest::Search(args.clone())),
            Err((payload, result)) => done(
                payload,
                Tool::WebSearchToolCall(agent::WebSearchToolCall {
                    args: Some(args.clone()),
                    result: Some(agent::WebSearchResult {
                        result: Some(result),
                    }),
                }),
            ),
        },
        Request::WebFetch(args) => match web_fetch(answered!(WebFetchRequestResponse), &args.url) {
            Ok(()) => Outcome::Approved(WebRequest::Fetch(args.clone())),
            Err((payload, result)) => done(
                payload,
                Tool::WebFetchToolCall(agent::WebFetchToolCall {
                    args: Some(args.clone()),
                    result: Some(agent::WebFetchResult {
                        result: Some(result),
                    }),
                }),
            ),
        },
        Request::SwitchMode(args) => {
            let answer = answered!(SwitchModeRequestResponse);
            let (payload, result) = switch_mode(answer, &args.target_mode_id);
            done(
                payload,
                Tool::SwitchModeToolCall(agent::SwitchModeToolCall {
                    args: Some(args.clone()),
                    result: Some(agent::SwitchModeResult {
                        result: Some(result),
                    }),
                }),
            )
        }
        Request::PrManagement(args) => {
            let result = answered!(PrManagementResult);
            done(
                pull_request(result),
                Tool::PrManagementToolCall(agent::PrManagementToolCall {
                    args: Some(args.clone()),
                    result: result.cloned(),
                }),
            )
        }
    }
}
