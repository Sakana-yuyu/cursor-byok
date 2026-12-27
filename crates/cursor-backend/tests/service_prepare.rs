//! The TurnPlan production assembly against Go `handleRunIntent`'s
//! preparation half.

use cursor_backend::service_intent::InboundIntent;
use cursor_backend::service_prepare::{PrepareSeams, prepare_turn_plan, user_message_text};
use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentRunRequest, ConversationAction, UserMessage, UserMessageAction,
};

fn budget(_: &str, _: &str, _: i32) -> i64 {
    128000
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

fn no_enrichment(_: &mut InboundIntent) {}

fn seams<'a>() -> PrepareSeams<'a> {
    PrepareSeams {
        bootstrap: cursor_backend::service_bootstrap::BootstrapSeams {
            store: None,
            resolve_budget_tokens: &budget,
            parent_link_for: &no_link,
            conversation_for_request: &no_conversation,
            read_disk_kv: &empty_reader,
        },
        enrich_request_context: &no_enrichment,
    }
}

fn intent() -> InboundIntent {
    InboundIntent {
        kind: "run".into(),
        request_id: "req-1".into(),
        conversation_id: "conv-1".into(),
        model_id: "model-1".into(),
        model_name: "Model One".into(),
        mode: cursor_proto::agent::v1::AgentMode::Agent as i32,
        has_explicit_mode: true,
        starts_run: true,
        user_message: Some(UserMessage {
            text: "  hello world  ".into(),
            message_id: "msg-1".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn user_message_action_message() -> AgentClientMessage {
    AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            action: Some(ConversationAction {
                action: Some(Action::UserMessageAction(UserMessageAction::default())),
                ..Default::default()
            }),
            ..Default::default()
        })),
    }
}

#[test]
fn a_plain_run_produces_a_save_plan() {
    let mut inbound = intent();
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_eq!(plan.request_id, "req-1");
    assert_eq!(plan.conversation_id, "conv-1");
    assert_eq!(plan.turn_seq, 1);
    assert_eq!(plan.model_id, "model-1");
    assert_eq!(plan.model_name, "Model One");
    assert_eq!(plan.persist, cursor_backend::service_run::Persist::Memory);
    assert!(plan.rewind_prefix.is_empty());
    assert!(!plan.entries.is_empty(), "the turn builds entries");
    assert!(plan.conversation.is_some());
}

#[test]
fn the_latest_user_text_is_the_trimmed_message() {
    assert_eq!(
        user_message_text(Some(&UserMessage {
            text: "  hi  ".into(),
            ..Default::default()
        })),
        "hi"
    );
    assert_eq!(user_message_text(None), "");
    let mut inbound = intent();
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_eq!(plan.latest_user_text, "hello world");
}

#[test]
fn the_enrichment_seam_runs_before_bootstrap() {
    use std::sync::Mutex;
    let log: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let enrich = |_: &mut InboundIntent| {
        log.lock().unwrap().push("enrich");
    };
    let seams = PrepareSeams {
        enrich_request_context: &enrich,
        bootstrap: cursor_backend::service_bootstrap::BootstrapSeams {
            store: None,
            resolve_budget_tokens: &budget,
            parent_link_for: &no_link,
            conversation_for_request: &no_conversation,
            read_disk_kv: &empty_reader,
        },
    };
    let mut inbound = intent();
    prepare_turn_plan(&mut inbound, &seams, false).unwrap();
    assert_eq!(log.lock().unwrap().as_slice(), ["enrich"]);
}

#[test]
fn a_store_backed_run_persists_as_save() {
    let root = std::env::temp_dir().join(format!("prepare-save-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let seams = PrepareSeams {
        bootstrap: cursor_backend::service_bootstrap::BootstrapSeams {
            store: Some(&store),
            resolve_budget_tokens: &budget,
            parent_link_for: &no_link,
            conversation_for_request: &no_conversation,
            read_disk_kv: &empty_reader,
        },
        enrich_request_context: &no_enrichment,
    };
    let mut inbound = intent();
    let plan = prepare_turn_plan(&mut inbound, &seams, false).unwrap();
    assert_eq!(plan.persist, cursor_backend::service_run::Persist::Save);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_rewind_without_a_matching_message_in_history() {
    // Even with a user-message action, an empty history means the rewind
    // can never apply (Go `message_id_not_found`).
    let mut inbound = intent();
    inbound.client_message = Some(user_message_action_message());
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_ne!(
        plan.persist,
        cursor_backend::service_run::Persist::Rewind,
        "nothing to rewind to"
    );
    assert!(plan.rewind_prefix.is_empty());
}

#[test]
fn user_message_action_detection_follows_the_action_oneof() {
    let mut inbound = intent();
    assert!(
        inbound.client_message.is_none(),
        "the fixture starts without a client message"
    );
    inbound.client_message = Some(user_message_action_message());
    // Rewind evaluation requires a matching history entry, so here just
    // check the detection doesn't error and the plan builds.
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_eq!(plan.turn_seq, 1);
}

fn user_message_entry(
    seq: i64,
    turn_seq: i64,
    message_id: &str,
) -> cursor_backend::history::HistoryEntry {
    let payload = format!("{{\"messageId\":\"{message_id}\",\"text\":\"stored\"}}");
    cursor_backend::history::HistoryEntry {
        seq,
        turn_seq,
        kind: "user_message".into(),
        role: "user".into(),
        payload: serde_json::value::RawValue::from_string(payload).ok(),
        ..Default::default()
    }
}

#[test]
fn a_matching_older_message_rewinds_the_plan() {
    let root = std::env::temp_dir().join(format!("prepare-rewind-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let existing = cursor_backend::history::ConversationFile {
        conversation_id: "conv-1".into(),
        mode: "agent".into(),
        next_turn_seq: 4,
        ..Default::default()
    };
    store
        .save_with_entries(
            "conv-1",
            Some(&existing),
            vec![
                user_message_entry(1, 1, "msg-1"),
                cursor_backend::history::HistoryEntry {
                    seq: 2,
                    turn_seq: 2,
                    kind: "user_message".into(),
                    role: "user".into(),
                    ..Default::default()
                },
                cursor_backend::history::HistoryEntry {
                    seq: 3,
                    turn_seq: 3,
                    kind: "user_message".into(),
                    role: "user".into(),
                    ..Default::default()
                },
            ],
        )
        .unwrap();
    let seams = PrepareSeams {
        bootstrap: cursor_backend::service_bootstrap::BootstrapSeams {
            store: Some(&store),
            resolve_budget_tokens: &budget,
            parent_link_for: &no_link,
            conversation_for_request: &no_conversation,
            read_disk_kv: &empty_reader,
        },
        enrich_request_context: &no_enrichment,
    };
    // The client resends turn 1's message while the server already ran
    // turns 2 and 3: the run rewinds to turn 1.
    let mut inbound = intent();
    inbound.client_message = Some(user_message_action_message());
    let plan = prepare_turn_plan(&mut inbound, &seams, false).unwrap();
    assert_eq!(
        plan.persist,
        cursor_backend::service_run::Persist::Rewind,
        "the rewind applies"
    );
    assert_eq!(plan.turn_seq, 1, "the target turn is the matched one");
    assert!(
        plan.rewind_prefix.is_empty(),
        "turn 1 has no earlier turns in the prefix"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_rewind_to_a_later_turn_keeps_the_earlier_prefix() {
    let root = std::env::temp_dir().join(format!("prepare-rewind2-{}", std::process::id()));
    let store = cursor_backend::history::ConversationFileStore::new(&root);
    let existing = cursor_backend::history::ConversationFile {
        conversation_id: "conv-1".into(),
        mode: "agent".into(),
        next_turn_seq: 4,
        ..Default::default()
    };
    store
        .save_with_entries(
            "conv-1",
            Some(&existing),
            vec![
                user_message_entry(1, 1, "msg-other"),
                user_message_entry(2, 2, "msg-1"),
                cursor_backend::history::HistoryEntry {
                    seq: 3,
                    turn_seq: 3,
                    kind: "user_message".into(),
                    role: "user".into(),
                    ..Default::default()
                },
            ],
        )
        .unwrap();
    let seams = PrepareSeams {
        bootstrap: cursor_backend::service_bootstrap::BootstrapSeams {
            store: Some(&store),
            resolve_budget_tokens: &budget,
            parent_link_for: &no_link,
            conversation_for_request: &no_conversation,
            read_disk_kv: &empty_reader,
        },
        enrich_request_context: &no_enrichment,
    };
    let mut inbound = intent();
    inbound.client_message = Some(user_message_action_message());
    let plan = prepare_turn_plan(&mut inbound, &seams, false).unwrap();
    assert_eq!(plan.persist, cursor_backend::service_run::Persist::Rewind);
    assert_eq!(plan.turn_seq, 2);
    assert_eq!(
        plan.rewind_prefix.len(),
        1,
        "the turn-1 entry survives in the prefix"
    );
    assert_eq!(plan.rewind_prefix[0].turn_seq, 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn client_turn_count_comes_from_the_conversation_state() {
    let mut inbound = intent();
    inbound.conversation_state = Some(Default::default());
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_eq!(plan.client_turn_count, Some(0));
    let mut inbound = intent();
    let plan = prepare_turn_plan(&mut inbound, &seams(), false).unwrap();
    assert_eq!(plan.client_turn_count, None);
}
