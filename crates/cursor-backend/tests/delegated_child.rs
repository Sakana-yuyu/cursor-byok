//! The conversation of a delegated worker.

use cursor_backend::delegated_child::{Origin, build_child_conversation};
use cursor_backend::delegated_pass::Identity;
use cursor_backend::history::ConversationFile;

fn parent() -> ConversationFile {
    ConversationFile {
        conversation_id: "parent".into(),
        root_conversation_id: " root-of-parent ".into(),
        parent_conversation_id: "grand".into(),
        parent_tool_call_id: "old-call".into(),
        subagent_type_name: "explore".into(),
        current_request_id: "old-request".into(),
        token_details_used_tokens: 900,
        token_details_max_tokens: 1000,
        token_details_usage_view: "view".into(),
        usage_anchor_tokens: 5,
        usage_anchor_message_count: 6,
        next_turn_seq: 4,
        next_entry_seq: 9,
        mode: "agent".into(),
        current_plan_text: "plan".into(),
        ..ConversationFile::default()
    }
}

fn identity() -> Identity {
    Identity::new("task", 3)
}

#[test]
fn the_child_is_the_parent_under_new_ids_without_its_usage() {
    let parent = parent();
    let origin = Origin {
        conversation_id: " parent ",
        root_conversation_id: "  ",
        parent_tool_call: " call-1 ",
        subagent_type: "",
    };
    let child = build_child_conversation(Some(&parent), &origin, &identity(), 128_000);
    assert_eq!(child.conversation_id, "task-local-3-conversation");
    assert_eq!(child.parent_conversation_id, "parent");
    assert_eq!(child.root_conversation_id, "root-of-parent");
    assert_eq!(child.parent_tool_call_id, "call-1");
    assert_eq!(child.subagent_type_name, "generalPurpose");
    assert_eq!(child.current_request_id, "task-local-3-request");
    assert_eq!(child.token_details_used_tokens, 0);
    assert_eq!(child.token_details_max_tokens, 128_000);
    assert_eq!(child.usage_anchor_tokens, 0);
    assert_eq!(child.usage_anchor_message_count, 0);
    // The rest is the parent's.
    assert_eq!(child.token_details_usage_view, "view");
    assert_eq!(child.next_turn_seq, 4);
    assert_eq!(child.mode, "agent");
    assert_eq!(child.current_plan_text, "plan");
    // The parent is left as it was.
    assert_eq!(parent.conversation_id, "parent");
    assert_eq!(parent.token_details_used_tokens, 900);
}

#[test]
fn the_root_comes_from_the_request_first() {
    let parent = parent();
    let origin = Origin {
        conversation_id: "parent",
        root_conversation_id: " req-root ",
        parent_tool_call: "",
        subagent_type: " explore ",
    };
    let child = build_child_conversation(Some(&parent), &origin, &identity(), 0);
    assert_eq!(child.root_conversation_id, "req-root");
    assert_eq!(child.subagent_type_name, "explore");
    assert_eq!(child.token_details_max_tokens, 0);
}

#[test]
fn with_no_parent_the_conversation_starts_empty() {
    let origin = Origin {
        conversation_id: "gone",
        ..Origin::default()
    };
    let child = build_child_conversation(None, &origin, &identity(), 10);
    assert_eq!(child.parent_conversation_id, "gone");
    // No root of its own: the parent's id stands for it.
    assert_eq!(child.root_conversation_id, "gone");
    assert_eq!((child.next_turn_seq, child.next_entry_seq), (1, 1));
    assert!(child.entries.is_empty());

    let child = build_child_conversation(None, &Origin::default(), &identity(), 10);
    assert_eq!(child.parent_conversation_id, "");
    assert_eq!(child.root_conversation_id, "task-local-3-conversation");
}
