//! The RunSSE parent-link registry against the Go semantics.

use cursor_backend::parent_link::{
    CHILD_PARENT_LINK_RETENTION_SECS, ChildParentLinkRegistry, child_parent_link_empty,
    parse_child_parent_link,
};

fn link(parent_request: &str, tool_call: &str) -> cursor_backend::runtime_summary::ChildParentLink {
    parse_child_parent_link(parent_request, " root-req ", tool_call)
}

#[test]
fn parsing_trims_the_header_values() {
    let parsed = parse_child_parent_link(" parent-req ", " root-req ", " call-1 ");
    assert_eq!(parsed.parent_request_id, "parent-req");
    assert_eq!(parsed.root_parent_request_id, "root-req");
    assert_eq!(parsed.parent_tool_call_id, "call-1");
}

#[test]
fn a_link_is_empty_without_both_ids() {
    assert!(child_parent_link_empty(&link("", "")));
    assert!(child_parent_link_empty(&link("  ", "")));
    assert!(
        !child_parent_link_empty(&link("parent", "")),
        "either id is enough to be non-empty"
    );
    assert!(!child_parent_link_empty(&link("", "call")));
}

#[test]
fn empty_records_are_never_remembered() {
    let mut registry = ChildParentLinkRegistry::default();
    assert!(registry.remember("child-req", link("", ""), 100).is_none());
    assert!(registry.remember("", link("parent", "call"), 100).is_none());
    assert!(
        registry
            .remember("  ", link("parent", "call"), 100)
            .is_none()
    );
    assert!(registry.lookup("child-req").is_none());
}

#[test]
fn remember_then_lookup_round_trips() {
    let mut registry = ChildParentLinkRegistry::default();
    let recorded = registry
        .remember(" child-req ", link("parent", "call-1"), 100)
        .expect("recorded");
    assert_eq!(recorded.parent_request_id, "parent");
    let found = registry.lookup("child-req").expect("lookup");
    assert_eq!(found.parent_tool_call_id, "call-1");
    assert_eq!(found.root_parent_request_id, "root-req");
}

#[test]
fn writes_prune_the_expired_records_first() {
    let mut registry = ChildParentLinkRegistry::default();
    registry.remember("old-child", link("parent", "call-old"), 100);
    let now = 100 + CHILD_PARENT_LINK_RETENTION_SECS + 1;
    registry.remember("new-child", link("parent", "call-new"), now);
    assert!(
        registry.lookup("old-child").is_none(),
        "the write-time prune drops the expired record"
    );
    assert!(registry.lookup("new-child").is_some());
}

#[test]
fn the_retention_boundary_keeps_the_cutoff_itself() {
    let mut registry = ChildParentLinkRegistry::default();
    registry.remember("edge", link("parent", "call"), 100);
    // Exactly at the cutoff: recorded_at >= now - retention keeps it.
    let now = 100 + CHILD_PARENT_LINK_RETENTION_SECS;
    registry.remember("trigger", link("parent", "call2"), now);
    assert!(registry.lookup("edge").is_some());
}

#[test]
fn the_reverse_index_matches_the_exact_pair() {
    let mut registry = ChildParentLinkRegistry::default();
    registry.remember("child-a", link("parent-1", "call-1"), 100);
    registry.remember("child-b", link("parent-1", "call-2"), 100);
    registry.remember("child-c", link("parent-2", "call-1"), 100);
    assert_eq!(
        registry.child_request_id_for_link("parent-1", "call-2"),
        Some("child-b".to_owned())
    );
    assert_eq!(
        registry
            .child_request_id_for_link(" parent-1 ", " call-1 ")
            .map(|_| "matched".to_owned()),
        Some("matched".to_owned()),
        "the query trims before comparing"
    );
    assert!(
        registry
            .child_request_id_for_link("parent-9", "call-1")
            .is_none()
    );
    assert!(registry.child_request_id_for_link("", "call-1").is_none());
    assert!(registry.child_request_id_for_link("parent-1", "").is_none());
}
