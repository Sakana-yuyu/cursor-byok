//! Replays cases recorded from the Go prompt engine. Messages are compared as
//! they would be stored, byte for byte.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_backend::model::types::Message;
use cursor_backend::prompt;
use cursor_proto::agent::v1 as agent;
use serde_json::{Value, json};

fn decoded<M: prost::Message + Default>(value: &Value) -> M {
    let bytes = STANDARD.decode(value.as_str().unwrap()).unwrap();
    M::decode(bytes.as_slice()).unwrap()
}

fn stored(messages: impl IntoIterator<Item = Message>) -> Value {
    messages
        .into_iter()
        .map(|message| prompt::encode(&message))
        .collect::<Vec<_>>()
        .into()
}

#[test]
fn replayed_messages_match_go() {
    let recorded = include_str!("golden/prompt.jsonl");
    for (number, line) in recorded.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let (ours, theirs) = match case["fn"].as_str().unwrap() {
            "call" => {
                let call: agent::ToolCall = decoded(&case["in"]);
                let id = case["id"].as_str().unwrap();
                let made = prompt::tool_call_descriptor(id, &call);
                let answered = prompt::tool_result_message(id, &call);
                assert_eq!(
                    prompt::tool_call_messages(id, &call).is_some(),
                    made.is_some() && answered.is_some()
                );
                (
                    json!({"call": stored(made), "result": stored(answered)}),
                    json!({"call": case["call"], "result": case["result"]}),
                )
            }
            "step" => (
                stored(prompt::legacy_step_messages(&decoded(&case["in"]))),
                case["out"].clone(),
            ),
            "context" => (
                stored(prompt::request_context_messages(
                    &decoded(&case["in"]),
                    case["today"].as_str().unwrap(),
                )),
                case["out"].clone(),
            ),
            "user" => {
                let sent: agent::UserMessage = decoded(&case["in"]);
                (
                    json!({
                        "out": stored(prompt::user_message(&sent)),
                        "commands": stored(prompt::cursor_commands_message(&sent)),
                    }),
                    json!({"out": case["out"], "commands": case["commands"]}),
                )
            }
            "stored" => {
                let message: Message = serde_json::from_str(case["in"].as_str().unwrap()).unwrap();
                (stored([message]), case["out"].clone())
            }
            other => panic!("unknown case {other}"),
        };
        assert_eq!(ours, theirs, "case {number}: {line:.900}");
    }
}

#[test]
fn stored_messages_are_read_back() {
    let stored = [
        r#"{"content":"hi","role":"user"}"#,
        "",
        r#"{"content":"nobody","role":" "}"#,
    ];
    let messages = prompt::decode(&stored).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(prompt::encode(&messages[0]), stored[0]);
    assert!(prompt::decode(&["{"]).is_err());
}
