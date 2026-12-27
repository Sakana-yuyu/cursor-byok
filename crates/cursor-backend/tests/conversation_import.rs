//! The conversation-state import, end to end against the Go assembly.

use cursor_backend::conversation_import::{
    clone_plan_registry_entries, import_conversation_state, new_model_message_entry,
};
use cursor_backend::imported_blobs::empty_disk_kv;
use cursor_backend::model::types::Message;
use cursor_proto::agent::v1::conversation_step::Message as StepMessage;
use cursor_proto::agent::v1::conversation_turn_structure::Turn;
use cursor_proto::agent::v1::{
    AgentConversationTurnStructure, AssistantMessage, ConversationStateStructure, ConversationStep,
    ConversationTurnStructure, PlanRegistryEntry, TodoItem, UserMessage,
};
use prost::Message as _;

fn state_with_turns(turns: Vec<Vec<u8>>) -> ConversationStateStructure {
    ConversationStateStructure {
        turns,
        ..Default::default()
    }
}

fn turn_bytes(text: &str, answer: &str) -> Vec<u8> {
    let user = UserMessage {
        text: text.into(),
        ..Default::default()
    };
    let step = ConversationStep {
        message: Some(StepMessage::AssistantMessage(AssistantMessage {
            text: answer.into(),
            ..Default::default()
        })),
    };
    ConversationTurnStructure {
        turn: Some(Turn::AgentConversationTurn(
            AgentConversationTurnStructure {
                user_message: user.encode_to_vec(),
                steps: vec![step.encode_to_vec()],
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

#[test]
fn model_message_entries_need_role_and_content() {
    // Empty everything drops out.
    assert!(
        new_model_message_entry(0, "", &Message::default())
            .unwrap()
            .is_none()
    );
    // A plain user message becomes an entry.
    let message = Message {
        role: "user".into(),
        content: "hello".into(),
        ..Default::default()
    };
    let entry = new_model_message_entry(3, "req", &message)
        .unwrap()
        .unwrap();
    assert_eq!(entry.kind, "model_message");
    assert_eq!(entry.role, "user");
    assert_eq!(entry.turn_seq, 3);
    assert_eq!(entry.request_id, "req");
    let payload: serde_json::Value =
        serde_json::from_str(entry.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["message"]["role"], "user");
    assert_eq!(payload["message"]["content"], "hello");
    // Go's omitempty: empty fields are absent, not null.
    assert!(payload["message"].get("tool_calls").is_none());
    assert!(payload["message"].get("reasoning_content").is_none());
}

#[test]
fn the_json_shape_matches_go_omitempty() {
    let message = Message {
        role: "assistant".into(),
        content: String::new(),
        tool_calls: vec![cursor_backend::model::types::ToolCall {
            id: "call-1".into(),
            call_type: "function".into(),
            function: cursor_backend::model::types::ToolFunction {
                name: "Read".into(),
                arguments: "{}".into(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let json = cursor_backend::conversation_import::model_message_json(&message);
    assert_eq!(json["role"], "assistant");
    assert_eq!(json["content"], "", "content is always present");
    assert_eq!(json["tool_calls"][0]["id"], "call-1");
    assert_eq!(json["tool_calls"][0]["type"], "function");
    assert_eq!(json["tool_calls"][0]["function"]["name"], "Read");
    assert!(
        json["tool_calls"][0].get("index").is_none(),
        "zero index omits"
    );
}

#[test]
fn plan_registry_entries_trim_and_backfill() {
    let mut entries = std::collections::HashMap::new();
    entries.insert(
        " plan-1 ".to_owned(),
        PlanRegistryEntry {
            id: String::new(),
            path: " /plans/x.md ".into(),
        },
    );
    entries.insert(
        String::new(),
        PlanRegistryEntry {
            id: "dropped".into(),
            ..Default::default()
        },
    );
    let cloned = clone_plan_registry_entries(&entries);
    assert_eq!(cloned.len(), 1);
    assert_eq!(cloned["plan-1"].id, "plan-1", "the key backs the id");
    assert_eq!(cloned["plan-1"].path, "/plans/x.md");
}

#[test]
fn an_inline_turn_imports_as_entries() {
    let mut conversation = cursor_backend::history::ConversationFile::default();
    let state = state_with_turns(vec![turn_bytes("question", "answer")]);
    let entries =
        import_conversation_state(&mut conversation, Some(&state), &[], &empty_disk_kv()).unwrap();
    let kinds: Vec<&str> = entries.iter().map(|entry| entry.kind.as_str()).collect();
    assert!(
        kinds.contains(&"model_message"),
        "the turn messages land as model_message entries: {kinds:?}"
    );
    // User and assistant both replayed.
    let roles: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.kind == "model_message")
        .map(|entry| entry.role.as_str())
        .collect();
    assert!(roles.contains(&"user"));
    assert!(roles.contains(&"assistant"));
    // No imported ids for inline turns, next turn sequence stays.
    assert!(conversation.imported_turn_ids.is_empty());
}

#[test]
fn missing_turn_blobs_raise_the_next_turn_seq() {
    let mut conversation = cursor_backend::history::ConversationFile::default();
    let reference = vec![9u8; 32];
    let state = state_with_turns(vec![reference]);
    let entries =
        import_conversation_state(&mut conversation, Some(&state), &[], &empty_disk_kv()).unwrap();
    assert_eq!(conversation.imported_turn_ids.len(), 1);
    assert_eq!(
        conversation.next_turn_seq, 2,
        "len(imported)+1 floors the next turn sequence"
    );
    // Nothing decodable: no model messages, no summary — possibly only
    // an empty runtime state which drops out too.
    let model_count = entries
        .iter()
        .filter(|entry| entry.kind == "model_message")
        .count();
    assert_eq!(model_count, 0);
}

#[test]
fn todos_and_plan_become_a_runtime_state_entry() {
    let mut conversation = cursor_backend::history::ConversationFile::default();
    let todo = TodoItem {
        id: "t1".into(),
        content: "finish the port".into(),
        status: cursor_proto::agent::v1::TodoStatus::Pending as i32,
        ..Default::default()
    };
    let mut state = state_with_turns(vec![turn_bytes("q", "a")]);
    state.todos = vec![todo.encode_to_vec()];
    let entries =
        import_conversation_state(&mut conversation, Some(&state), &[], &empty_disk_kv()).unwrap();
    let runtime = entries
        .iter()
        .find(|entry| entry.kind == "runtime_state")
        .expect("a runtime state entry");
    let payload: serde_json::Value =
        serde_json::from_str(runtime.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["todos"][0]["content"], "finish the port");
    assert_eq!(
        payload["todos"][0]["status"],
        cursor_proto::agent::v1::TodoStatus::Pending as i32,
        "protobuf enums marshal as numbers"
    );
}

#[test]
fn a_summary_only_state_becomes_a_compacted_summary() {
    let mut conversation = cursor_backend::history::ConversationFile::default();
    let summary = cursor_proto::agent::v1::ConversationSummary {
        summary: "we did things".into(),
    };
    let state = ConversationStateStructure {
        summary: Some(summary.encode_to_vec()),
        ..Default::default()
    };
    let entries =
        import_conversation_state(&mut conversation, Some(&state), &[], &empty_disk_kv()).unwrap();
    let compacted = entries
        .iter()
        .find(|entry| entry.kind == "compacted_summary")
        .expect("a compacted summary entry");
    let payload: serde_json::Value =
        serde_json::from_str(compacted.payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["summary"], "we did things");
    assert_eq!(payload["trigger"], "imported_conversation_state");
}
