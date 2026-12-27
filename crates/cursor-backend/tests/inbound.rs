//! Replays what Go makes of client messages, given the same streams, stored
//! conversations and channels.

use cursor_backend::inbound::{
    Intent, Kind, SavedLoop, Selected, Session, Stream, SubagentChoice, decode,
};
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, AgentRunRequest, ConversationAction, ModelDetails,
    RequestedModel, agent_client_message::Message, conversation_action::Action,
};
use prost::Message as _;
use serde_json::{Value, json};

struct Recorded<'a>(&'a Value);

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

impl Session for Recorded<'_> {
    fn stream(&self, request_id: &str) -> Option<Stream> {
        assert_eq!(request_id, "r-1");
        let stream = self.0.get("stream")?;
        let mut model = Selected {
            model_id: text(&stream["model_id"]),
            model_name: text(&stream["model_name"]),
            thinking_effort: text(&stream["effort"]),
            context_window_tokens: stream["window"].as_i64().unwrap() as i32,
            max_mode: stream["max_mode"].as_bool().unwrap(),
            ..Selected::default()
        };
        if stream.get("subagents").is_some() {
            model
                .subagent_overrides
                .insert("plan".into(), SubagentChoice::Inherit);
            model.subagent_models = vec![RequestedModel {
                model_id: "from-stream".into(),
                ..Default::default()
            }];
            model.subagent_model_details = vec![ModelDetails {
                model_id: "from-stream".into(),
                ..Default::default()
            }];
        }
        Some(Stream {
            conversation_id: text(&stream["conversation_id"]),
            model,
            mode: AgentMode::try_from(stream["mode"].as_i64().unwrap() as i32).unwrap(),
            subagent_type_name: stream.get("subagent_type").map(text),
        })
    }

    fn has_active_conversation(&self, _: &str, _: &str) -> bool {
        self.0["active"].as_bool().unwrap()
    }

    fn saved_loop(&self, _: &str) -> Option<SavedLoop> {
        let saved = self.0.get("saved")?;
        Some(SavedLoop {
            status: text(&saved["status"]),
            current_request_id: text(&saved["request_id"]),
        })
    }

    fn channel_model_name(&self, model_id: &str) -> Option<String> {
        let channel = self.0.get("channel")?;
        let name = text(&channel["name"]).replace('%', model_id);
        [name, text(&channel["model"])]
            .iter()
            .map(|name| name.trim())
            .find(|name| !name.is_empty())
            .map(str::to_owned)
    }
}

fn proto<M: prost::Message + prost::Name>(message: &M) -> Value {
    cursor_proto::to_json(message).unwrap()
}

fn list<M: prost::Message + prost::Name>(messages: &[M]) -> Value {
    messages.iter().map(proto).collect()
}

fn summary(intent: &Intent) -> Value {
    let mut cancel_reason = "";
    let (kind, payload) = match &intent.kind {
        Kind::Run => ("run", Value::Null),
        Kind::Metadata => ("metadata", Value::Null),
        Kind::Cancel { reason } => {
            cancel_reason = reason;
            ("cancel", Value::Null)
        }
        Kind::ExecResult(message) => ("exec_result", proto(message.as_ref())),
        Kind::ExecControl(message) => ("exec_control", proto(message)),
        Kind::InteractionResult(message) => ("interaction_result", proto(message)),
        Kind::KvResult(message) => ("kv_result", proto(message)),
    };
    let overrides: serde_json::Map<String, Value> = intent
        .model
        .subagent_overrides
        .iter()
        .map(|(kind, choice)| {
            let value = match choice {
                SubagentChoice::Model {
                    model_id,
                    max_mode,
                    parameter_count,
                    built_in_model,
                    is_variant_string_representation,
                } => json!({
                    "selection": "model",
                    "model_id": model_id,
                    "max_mode": max_mode,
                    "parameters": parameter_count,
                    "built_in": built_in_model,
                    "variant": is_variant_string_representation,
                }),
                SubagentChoice::Inherit => json!({"selection": "inherit"}),
                SubagentChoice::Disabled => json!({"selection": "disabled"}),
            };
            (kind.clone(), value)
        })
        .collect();
    json!({
        "kind": kind,
        "request_id": intent.request_id,
        "conversation_id": intent.conversation_id,
        "model_id": intent.model.model_id,
        "model_name": intent.model.model_name,
        "effort": intent.model.thinking_effort,
        "window": intent.model.context_window_tokens,
        "max_mode": intent.model.max_mode,
        "overrides": overrides,
        "subagent_models": list(&intent.model.subagent_models),
        "subagent_details": list(&intent.model.subagent_model_details),
        "prompt": intent.custom_system_prompt,
        "mode": i32::from(intent.mode),
        "explicit": intent.has_explicit_mode,
        "source": intent.mode_source.as_str(),
        "starts_run": intent.starts_run,
        "force_new_turn": intent.force_new_turn,
        "prewarm": intent.prewarm,
        "subagent_type": intent.subagent_type_name,
        "state": intent.conversation_state.as_ref().map(proto),
        "blobs": list(&intent.pre_fetched_blobs),
        "user_message": intent.user_message.as_ref().map(proto),
        "request_context": intent.request_context.as_ref().map(proto),
        "mcp_provided": intent.mcp_tools_provided,
        "ignored": intent.ignored_reason,
        "compaction": intent.compaction.requested,
        "instruction": intent.compaction.instruction,
        "cancel_reason": cancel_reason,
        "payload": payload,
    })
}

#[test]
fn messages_decode_into_the_intents_go_makes() {
    let mut failures = Vec::new();
    let golden = include_str!("golden/inbound.jsonl");
    for (number, line) in golden.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let wire = hex::decode(row["message"].as_str().unwrap()).unwrap();
        let message = AgentClientMessage::decode(wire.as_slice()).unwrap();
        let request_id = row["request_id"].as_str().unwrap();
        let (key, actual) = match decode(&Recorded(&row), request_id, Some(&message)) {
            Ok(intent) => ("intent", summary(&intent)),
            Err(error) => ("error", error.to_string().into()),
        };
        if row.get(key) != Some(&actual) {
            let expected = row.get("intent").or_else(|| row.get("error")).unwrap();
            failures.push(match (expected.as_object(), actual.as_object()) {
                (Some(expected), Some(actual)) => {
                    let differing: Vec<String> = expected
                        .iter()
                        .filter(|(key, value)| actual.get(*key) != Some(value))
                        .map(|(key, value)| format!("{key}: go {value} rust {}", actual[key]))
                        .collect();
                    format!("row {number}: {}", differing.join("; "))
                }
                _ => format!("row {number}: go {expected}\n  rust {actual}"),
            });
        }
    }
    assert!(
        failures.is_empty(),
        "{} differ, first:\n{}",
        failures.len(),
        failures[..failures.len().min(12)].join("\n")
    );
}

#[test]
fn a_message_without_a_payload_is_refused() {
    let row = json!({});
    for message in [None, Some(AgentClientMessage::default())] {
        let error = decode(&Recorded(&row), "r-1", message.as_ref()).unwrap_err();
        assert_eq!(error.to_string(), "unsupported client message kind: ");
    }
    let heartbeat = AgentClientMessage {
        message: Some(Message::ClientHeartbeat(Default::default())),
    };
    let intent = decode(&Recorded(&row), " r-1 ", Some(&heartbeat)).unwrap();
    assert_eq!(
        (intent.kind, intent.request_id.as_str()),
        (Kind::Metadata, "r-1")
    );
}

/// Go's store never hands back a blank request id, so no recording has one.
#[test]
fn a_blank_saved_request_id_leaves_nothing_to_resume() {
    let run = AgentRunRequest {
        conversation_id: Some("c-1".into()),
        action: Some(ConversationAction {
            action: Some(Action::ResumeAction(Default::default())),
            ..Default::default()
        }),
        ..Default::default()
    };
    let message = AgentClientMessage {
        message: Some(Message::RunRequest(run)),
    };
    for (saved_id, expected) in [(" ", Kind::Metadata), ("r-0", Kind::Run)] {
        let row = json!({"active": false, "saved": {"status": "", "request_id": saved_id}});
        let intent = decode(&Recorded(&row), "r-1", Some(&message)).unwrap();
        assert_eq!(intent.kind, expected, "{saved_id:?}");
    }
}
