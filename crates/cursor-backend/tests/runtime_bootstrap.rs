//! The pieces a run's conversation bootstrap is built from: the fresh
//! conversation, the budget application and the child parent link.

use cursor_backend::runtime_summary::{
    ChildParentLink, apply_conversation_context_budget, apply_resolved_child_parent_link,
    new_runtime_conversation,
};
use cursor_proto::agent::v1::AgentMode;

#[test]
fn a_new_conversation_starts_at_turn_one_rooted_at_itself() {
    let conversation = new_runtime_conversation("  conv-1  ", AgentMode::Agent).unwrap();
    assert_eq!(conversation.conversation_id, "conv-1");
    assert_eq!(conversation.root_conversation_id, "conv-1");
    assert_eq!(conversation.mode, "agent");
    assert_eq!(conversation.next_turn_seq, 1);
    assert_eq!(conversation.next_entry_seq, 1);
    assert!(conversation.entries.is_empty());
    assert!(
        new_runtime_conversation("c", AgentMode::Unspecified).is_err(),
        "a mode without an alias is an error, as in Go"
    );
}

#[test]
fn a_changed_budget_invalidates_measurements() {
    let mut conversation = new_runtime_conversation("c", AgentMode::Agent).unwrap();
    conversation.token_details_usage_view = "view".into();
    conversation.usage_anchor_tokens = 100;
    conversation.auto_compaction_pending = true;
    apply_conversation_context_budget(&mut conversation, 64_000);
    assert_eq!(conversation.token_details_max_tokens, 64_000);
    assert!(
        conversation.token_details_usage_view.is_empty(),
        "the rendered view described the old budget"
    );
    assert_eq!(conversation.usage_anchor_tokens, 0, "the anchor is cleared");
    assert!(
        !conversation.auto_compaction_pending,
        "pending pressure is cleared"
    );
    // Same budget again: nothing happens (the view is not re-cleared).
    conversation.token_details_usage_view = "rebuilt".into();
    apply_conversation_context_budget(&mut conversation, 64_000);
    assert_eq!(conversation.token_details_usage_view, "rebuilt");
    // Zero means no budget was resolved: untouched.
    apply_conversation_context_budget(&mut conversation, 0);
    assert_eq!(conversation.token_details_max_tokens, 64_000);
}

#[test]
fn the_parent_link_only_fills_empty_fields() {
    let mut conversation = new_runtime_conversation("child", AgentMode::Agent).unwrap();
    let link = ChildParentLink {
        parent_tool_call_id: "tc-1".into(),
        parent_request_id: "req-parent".into(),
        root_parent_request_id: "req-root".into(),
    };
    let resolve = |request: &str| match request {
        "req-parent" => "parent-conv".to_owned(),
        "req-root" => "root-conv".to_owned(),
        _ => String::new(),
    };
    assert!(apply_resolved_child_parent_link(
        &mut conversation,
        &link,
        &resolve
    ));
    assert_eq!(conversation.parent_tool_call_id, "tc-1");
    assert_eq!(conversation.parent_conversation_id, "parent-conv");
    assert_eq!(
        conversation.root_conversation_id, "root-conv",
        "the root resolves from the root parent request, not the direct parent"
    );
    // A second application changes nothing.
    assert!(!apply_resolved_child_parent_link(
        &mut conversation,
        &link,
        &resolve
    ));
}

#[test]
fn the_root_falls_back_to_the_parent_chain() {
    let mut conversation = new_runtime_conversation("child", AgentMode::Agent).unwrap();
    let link = ChildParentLink {
        parent_tool_call_id: "tc-1".into(),
        parent_request_id: "req-parent".into(),
        root_parent_request_id: "req-unknown".into(),
    };
    let resolve = |request: &str| match request {
        "req-parent" => "parent-conv".to_owned(),
        _ => String::new(),
    };
    apply_resolved_child_parent_link(&mut conversation, &link, &resolve);
    assert_eq!(
        conversation.root_conversation_id, "parent-conv",
        "an unresolvable root request falls back to the parent conversation"
    );
}

#[test]
fn a_self_root_is_never_written() {
    let mut conversation = new_runtime_conversation("child", AgentMode::Agent).unwrap();
    let link = ChildParentLink {
        parent_tool_call_id: "".into(),
        parent_request_id: "req-self".into(),
        root_parent_request_id: "req-self".into(),
    };
    let resolve = |_: &str| "child".to_owned();
    apply_resolved_child_parent_link(&mut conversation, &link, &resolve);
    assert_eq!(
        conversation.root_conversation_id, "child",
        "resolving to itself leaves the bootstrap default alone"
    );
    assert!(conversation.parent_conversation_id.is_empty());
}
