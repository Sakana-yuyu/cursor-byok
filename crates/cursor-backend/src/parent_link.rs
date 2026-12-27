//! The parent-link record of a native subagent's RunSSE call (Go
//! `backend/forwarder/native_parent_link.go`): the client sends the
//! parent linkage only as HTTP headers on the child run, so the service
//! remembers them per child request id and backfills the child
//! conversation's metadata whichever order the pieces arrive in.
//!
//! The registry itself is pure; resolving a request id to its
//! conversation stays a service seam.

use std::collections::HashMap;

use crate::runtime_summary::ChildParentLink;

pub const HEADER_PARENT_REQUEST_ID: &str = "x-parent-request-id";
pub const HEADER_ROOT_PARENT_REQUEST_ID: &str = "x-root-parent-request-id";
pub const HEADER_PARENT_AGENT_TOOL_CALL_ID: &str = "x-parent-agent-tool-call-id";

/// Go `childParentLinkRetention`: the records outlive the longest
/// subagent run with room to spare (two hours, in seconds).
pub const CHILD_PARENT_LINK_RETENTION_SECS: i64 = 2 * 60 * 60;

/// Go `parseChildParentLink`: the three header values, trimmed. Times
/// are unix seconds.
pub fn parse_child_parent_link(
    parent_request_id: &str,
    root_parent_request_id: &str,
    parent_tool_call_id: &str,
) -> ChildParentLink {
    ChildParentLink {
        parent_request_id: parent_request_id.trim().to_owned(),
        root_parent_request_id: root_parent_request_id.trim().to_owned(),
        parent_tool_call_id: parent_tool_call_id.trim().to_owned(),
    }
}

/// Go `childParentLink.empty`.
pub fn child_parent_link_empty(link: &ChildParentLink) -> bool {
    link.parent_request_id.trim().is_empty() && link.parent_tool_call_id.trim().is_empty()
}

/// The per-request records with their retention pruning (the map behind
/// Go's `childParentLinkMu`).
#[derive(Default)]
pub struct ChildParentLinkRegistry {
    links: HashMap<String, (ChildParentLink, i64)>,
}

impl ChildParentLinkRegistry {
    /// Go `rememberChildParentLink`'s bookkeeping half: empty request
    /// ids and empty links record nothing, and every write prunes the
    /// records past the retention window first. `now` is unix seconds.
    /// Returns the link when it was recorded.
    pub fn remember(
        &mut self,
        request_id: &str,
        link: ChildParentLink,
        now: i64,
    ) -> Option<ChildParentLink> {
        let request_id = request_id.trim();
        if request_id.is_empty() || child_parent_link_empty(&link) {
            return None;
        }
        self.prune(now);
        self.links
            .insert(request_id.to_owned(), (link.clone(), now));
        Some(link)
    }

    /// Go `childParentLinkFor`: trimmed lookup, empty links count as
    /// missing.
    pub fn lookup(&self, request_id: &str) -> Option<&ChildParentLink> {
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return None;
        }
        self.links
            .get(request_id)
            .map(|(link, _)| link)
            .filter(|link| !child_parent_link_empty(link))
    }

    /// Drop the records older than the retention window (Go
    /// `pruneChildParentLinksLocked`).
    pub fn prune(&mut self, now: i64) {
        let cutoff = now - CHILD_PARENT_LINK_RETENTION_SECS;
        self.links
            .retain(|_, (_, recorded_at)| *recorded_at >= cutoff);
    }

    /// The reverse index behind `childConversationIDForNativeDelegation`:
    /// the child request whose recorded link carries exactly this
    /// (parent request, tool call) pair.
    pub fn child_request_id_for_link(
        &self,
        parent_request_id: &str,
        parent_tool_call_id: &str,
    ) -> Option<String> {
        let parent_request_id = parent_request_id.trim();
        let parent_tool_call_id = parent_tool_call_id.trim();
        if parent_request_id.is_empty() || parent_tool_call_id.is_empty() {
            return None;
        }
        // Go scans a map in unspecified order; any match is the same
        // record in practice because request ids are unique per run.
        for (request_id, (link, _)) in &self.links {
            if link.parent_request_id.trim() == parent_request_id
                && link.parent_tool_call_id.trim() == parent_tool_call_id
            {
                return Some(request_id.clone());
            }
        }
        None
    }
}
