//! Replays cases recorded from the Go interaction bridge.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_backend::bridge::ToolInvocation;
use cursor_backend::bridge::interaction::{InteractionBridge, Outcome, WebRequest, apply};
use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use serde_json::Value;

use agent::interaction_response::Result as Answer;
use agent::tool_call::Tool;

fn decoded<M: prost::Message + Default>(value: &Value) -> M {
    let bytes = STANDARD.decode(value.as_str().unwrap()).unwrap();
    M::decode(bytes.as_slice()).unwrap()
}

fn call(case: &Value) -> ToolInvocation {
    ToolInvocation {
        call_id: "call-1".into(),
        name: case["name"].as_str().unwrap().into(),
        arguments: case["arguments"].as_str().unwrap().into(),
    }
}

/// Go words what its JSON decoder rejects in its own way; only what comes
/// ahead of that wording can match.
fn comparable(error: &str) -> &str {
    let json = [
        "json:",
        "invalid character",
        "unexpected end",
        "unexpected EOF",
        "invalid tool arguments",
        "multiple top-level",
    ];
    if json.iter().any(|mark| error.contains(mark))
        || error.contains(" must ")
            && !error.contains("decode todos")
            && !error.contains("decode phases")
    {
        error.split(" failed").next().unwrap()
    } else {
        error
    }
}

#[test]
fn asking_the_client_matches_go() {
    for line in include_str!("golden/bridge_interaction_open.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let outcome = InteractionBridge::default().open(&call(&case));
        match (outcome, case["error"].as_str()) {
            (Ok((server, _)), None) => {
                let expected: agent::AgentServerMessage = decoded(&case["message"]);
                assert_eq!(server, expected, "{line:.400}");
            }
            (Err(error), Some(expected)) => {
                let error = error.to_string();
                if expected.starts_with("unsupported interaction tool") {
                    assert!(error.starts_with("unsupported"), "{line:.400}");
                } else if comparable(expected) != expected {
                    assert!(
                        error.starts_with(comparable(expected)),
                        "{error} / {line:.400}"
                    );
                } else {
                    assert_eq!(error, expected, "{line:.400}");
                }
            }
            (outcome, _) => panic!("{outcome:?} for {line:.400}"),
        }
    }
}

#[test]
fn answers_match_go() {
    for line in include_str!("golden/bridge_interaction_results.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let (_, pending) = InteractionBridge::default().open(&call(&case)).unwrap();
        let response: agent::InteractionResponse = decoded(&case["response"]);
        let Outcome::Done {
            payload,
            call: mut ours,
        } = apply(&response, &pending)
        else {
            panic!("nothing was approved: {line:.400}");
        };
        assert_eq!(payload, case["payload"].as_str().unwrap(), "{line:.400}");
        let mut theirs: agent::ToolCall = decoded(&case["call"]);
        // Two places where this keeps more of what was asked than Go does.
        match (&mut ours.tool, &mut theirs.tool) {
            (Some(Tool::WebSearchToolCall(a)), Some(Tool::WebSearchToolCall(b))) => {
                a.args = None;
                b.args = None;
            }
            (Some(Tool::PrManagementToolCall(a)), Some(Tool::PrManagementToolCall(b))) => {
                assert_eq!(b.args.as_ref().unwrap().action, None);
                a.args.as_mut().unwrap().action = None;
            }
            _ => {}
        }
        assert_eq!(ours.encode_to_vec(), theirs.encode_to_vec(), "{line:.400}");
    }
}

#[test]
fn approved_web_requests_are_handed_back() {
    let bridge = InteractionBridge::default();
    let open = |name: &str, arguments: &str| {
        let call = ToolInvocation {
            call_id: "call-1".into(),
            name: name.into(),
            arguments: arguments.into(),
        };
        bridge.open(&call).unwrap().1
    };

    let response = agent::InteractionResponse {
        result: Some(Answer::WebSearchRequestResponse(
            agent::WebSearchRequestResponse {
                result: Some(agent::web_search_request_response::Result::Approved(
                    Default::default(),
                )),
            },
        )),
        ..Default::default()
    };
    // Asked for under the other name, the term must still be there to search.
    let outcome = apply(&response, &open("WebSearch", r#"{"query":" rust "}"#));
    let search = agent::WebSearchArgs {
        search_term: "rust".into(),
        tool_call_id: "call-1".into(),
    };
    assert_eq!(outcome, Outcome::Approved(WebRequest::Search(search)));

    let response = agent::InteractionResponse {
        result: Some(Answer::WebFetchRequestResponse(
            agent::WebFetchRequestResponse {
                result: Some(agent::web_fetch_request_response::Result::Approved(
                    Default::default(),
                )),
            },
        )),
        ..Default::default()
    };
    let outcome = apply(
        &response,
        &open("WebFetch", r#"{"url":"https://example.com"}"#),
    );
    let fetch = agent::WebFetchArgs {
        url: "https://example.com".into(),
        tool_call_id: "call-1".into(),
    };
    assert_eq!(outcome, Outcome::Approved(WebRequest::Fetch(fetch)));
}
