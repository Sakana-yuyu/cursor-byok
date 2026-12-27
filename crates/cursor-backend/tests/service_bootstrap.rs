//! The run bootstrap assembly against Go `bootstrapRuntimeConversation`.

use cursor_backend::service_bootstrap::{BootstrapSeams, bootstrap_runtime_conversation};
use cursor_backend::service_intent::InboundIntent;
use cursor_proto::agent::v1::conversation_step::Message as StepMessage;
use cursor_proto::agent::v1::conversation_turn_structure::Turn;
use cursor_proto::agent::v1::{
    AgentConversationTurnStructure, AssistantMessage, ConversationStateStructure, ConversationStep,
    ConversationTurnStructure, UserMessage,
};
use prost::Message as _;

fn intent() -> InboundIntent {
    InboundIntent {
        kind: "run".into(),
        request_id: "req-1".into(),
        conversation_id: "conv-1".into(),
        mode: cursor_proto::agent::v1::AgentMode::Agent as i32,
        has_explicit_mode: true,
        starts_run: true,
        user_message: Some(UserMessage {
            text: "hello".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn budget_128k(_: &str, _: &str, _: i32) -> i64 {
    128000
}

fn budget_zero(_: &str, _: &str, _: i32) -> i64 {
    0
}

fn no_link(_: &str) -> Option<cursor_backend::runtime_summary::ChildParentLink> {
    None
}

fn no_conversation(_: &str) -> String {
    String::new()
}

fn empty_reader(_: &[String]) -> Result<std::collections::HashMap<String, Vec<u8>>, String> {
    Ok(std::collections::HashMap::new())
}

fn seams<'a>() -> BootstrapSeams<'a> {
    BootstrapSeams {
        store: None,
        resolve_budget_tokens: &budget_128k,
        parent_link_for: &no_link,
        conversation_for_request: &no_conversation,
        read_disk_kv: &empty_reader,
    }
}

#[test]
fn a_fresh_conversation_bootstraps_in_memory() {
    let outcome = bootstrap_runtime_conversation(&intent(), &seams()).unwrap();
    assert_eq!(outcome.conversation.conversation_id, "conv-1");
    assert_eq!(
        outcome.conversation.root_conversation_id, "conv-1",
        "the root defaults to itself"
    );
    assert_eq!(outcome.conversation.mode, "agent");
    assert_eq!(
        outcome.effective_mode,
        cursor_proto::agent::v1::AgentMode::Agent
    );
    assert_eq!(outcome.turn_seq, 1);
    // The loop fields are stamped.
    assert_eq!(outcome.conversation.current_request_id, "req-1");
    assert_eq!(outcome.conversation.current_turn_seq, 1);
    assert_eq!(outcome.conversation.current_loop_id, "1:req-1");
    assert_eq!(outcome.conversation.current_loop_status, "running");
    assert_eq!(
        outcome.conversation.next_turn_seq, 2,
        "the next turn sequence advances past the taken one"
    );
    // The budget applies.
    assert_eq!(outcome.conversation.token_details_max_tokens, 128000);
    // Entries carry the turn's user message.
    assert!(
        outcome
            .entries
            .iter()
            .any(|entry| entry.kind == "model_message" || entry.kind == "user_message"),
        "the turn builds entries: {:?}",
        outcome
            .entries
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_budget_falls_back_to_the_projection() {
    let seams = BootstrapSeams {
        resolve_budget_tokens: &budget_zero,
        ..seams()
    };
    let outcome = bootstrap_runtime_conversation(&intent(), &seams).unwrap();
    assert_eq!(
        outcome.conversation.token_details_max_tokens,
        cursor_backend::compaction_summary::PROJECTED_CONVERSATION_MAX_TOKENS as u32,
        "no resolution means the projected fallback"
    );
}

#[test]
fn explicit_mode_overrides_but_inexplicit_only_fills_empty() {
    // Inexplicit: the stored mode wins.
    let mut stored = intent();
    stored.has_explicit_mode = false;
    stored.mode = cursor_proto::agent::v1::AgentMode::Ask as i32;
    let outcome = bootstrap_runtime_conversation(&stored, &seams()).unwrap();
    assert_eq!(
        outcome.conversation.mode, "ask",
        "a fresh conversation takes the intent mode when nothing is stored"
    );

    // Explicit rewrite on a conversation that already has a mode: the
    // store is what carries one, so use one.
    let root = std::env::temp_dir().join(format!("boot-test-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let existing = cursor_backend::history::ConversationFile {
        conversation_id: "conv-1".into(),
        mode: "plan".into(),
        ..Default::default()
    };
    store
        .save_with_entries("conv-1", Some(&existing), vec![])
        .unwrap();
    let seams_with_store = BootstrapSeams {
        store: Some(&store),
        ..seams()
    };
    let mut loaded = intent();
    loaded.has_explicit_mode = false;
    loaded.mode = cursor_proto::agent::v1::AgentMode::Ask as i32;
    let outcome = bootstrap_runtime_conversation(&loaded, &seams_with_store).unwrap();
    assert_eq!(
        outcome.conversation.mode, "plan",
        "an inexplicit mode does not overwrite the stored one"
    );
    assert_eq!(
        outcome.effective_mode,
        cursor_proto::agent::v1::AgentMode::Plan
    );
    let mut explicit = intent();
    explicit.has_explicit_mode = true;
    explicit.mode = cursor_proto::agent::v1::AgentMode::Debug as i32;
    let outcome = bootstrap_runtime_conversation(&explicit, &seams_with_store).unwrap();
    assert_eq!(outcome.conversation.mode, "debug", "explicit rewrites");
    let _ = std::fs::remove_dir_all(&root);
}

fn imported_state() -> ConversationStateStructure {
    let user = UserMessage {
        text: "imported question".into(),
        ..Default::default()
    };
    let step = ConversationStep {
        message: Some(StepMessage::AssistantMessage(AssistantMessage {
            text: "imported answer".into(),
            ..Default::default()
        })),
    };
    let turn = ConversationTurnStructure {
        turn: Some(Turn::AgentConversationTurn(
            AgentConversationTurnStructure {
                user_message: user.encode_to_vec(),
                steps: vec![step.encode_to_vec()],
                ..Default::default()
            },
        )),
    };
    ConversationStateStructure {
        turns: vec![turn.encode_to_vec()],
        ..Default::default()
    }
}

#[test]
fn an_empty_conversation_imports_the_client_state() {
    let mut inbound = intent();
    inbound.conversation_state = Some(imported_state());
    let outcome = bootstrap_runtime_conversation(&inbound, &seams()).unwrap();
    let model_entries = outcome
        .entries
        .iter()
        .filter(|entry| entry.kind == "model_message")
        .count();
    assert!(
        model_entries >= 2,
        "the imported turn's user and assistant messages lead the entries"
    );
    // Imported entries precede the current turn's.
    let first = &outcome.entries[0];
    assert_eq!(first.kind, "model_message");
}

#[test]
fn a_non_empty_conversation_skips_the_import() {
    let root = std::env::temp_dir().join(format!("boot-nonempty-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let existing = cursor_backend::history::ConversationFile {
        conversation_id: "conv-1".into(),
        mode: "agent".into(),
        ..Default::default()
    };
    store
        .save_with_entries(
            "conv-1",
            Some(&existing),
            vec![cursor_backend::history::HistoryEntry {
                seq: 1,
                turn_seq: 1,
                kind: "user_message".into(),
                role: "user".into(),
                ..Default::default()
            }],
        )
        .unwrap();
    let seams = BootstrapSeams {
        store: Some(&store),
        ..seams()
    };
    let mut inbound = intent();
    inbound.conversation_state = Some(imported_state());
    let outcome = bootstrap_runtime_conversation(&inbound, &seams).unwrap();
    let imported = outcome
        .entries
        .iter()
        .filter(|entry| {
            entry.kind == "model_message"
                && entry
                    .payload
                    .as_ref()
                    .is_some_and(|raw| raw.get().contains("imported"))
        })
        .count();
    assert_eq!(imported, 0, "a conversation with entries never imports");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_parent_link_fills_empty_fields_only() {
    let link = cursor_backend::runtime_summary::ChildParentLink {
        parent_request_id: "parent-req".into(),
        root_parent_request_id: "root-req".into(),
        parent_tool_call_id: "call-9".into(),
    };
    let link_lookup = |request_id: &str| (request_id == "req-1").then(|| link.clone());
    let resolver = |request_id: &str| match request_id {
        "parent-req" => "parent-conv".into(),
        "root-req" => "root-conv".into(),
        _ => String::new(),
    };
    let seams = BootstrapSeams {
        parent_link_for: &link_lookup,
        conversation_for_request: &resolver,
        ..seams()
    };
    let outcome = bootstrap_runtime_conversation(&intent(), &seams).unwrap();
    assert_eq!(outcome.conversation.parent_tool_call_id, "call-9");
    assert_eq!(outcome.conversation.parent_conversation_id, "parent-conv");
    assert_eq!(
        outcome.conversation.root_conversation_id, "root-conv",
        "the root resolves along the root parent request"
    );
}

#[test]
fn turn_seq_uses_and_advances_next_turn_seq() {
    let root = std::env::temp_dir().join(format!("boot-seq-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let existing = cursor_backend::history::ConversationFile {
        conversation_id: "conv-1".into(),
        mode: "agent".into(),
        next_turn_seq: 7,
        ..Default::default()
    };
    store
        .save_with_entries("conv-1", Some(&existing), vec![])
        .unwrap();
    let seams = BootstrapSeams {
        store: Some(&store),
        ..seams()
    };
    let outcome = bootstrap_runtime_conversation(&intent(), &seams).unwrap();
    assert_eq!(outcome.turn_seq, 7);
    assert_eq!(outcome.conversation.next_turn_seq, 8);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mcp_tools_clone_only_when_provided() {
    let mut inbound = intent();
    inbound.mcp_tools_provided = false;
    let outcome = bootstrap_runtime_conversation(&inbound, &seams()).unwrap();
    assert!(!outcome.conversation.mcp_tools_initialized);
}
