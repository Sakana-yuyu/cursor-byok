//! What the model no longer sees of canceled turns (Go
//! `backend/forwarder/projector.go`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use super::{HistoryEntry, Metadata};

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    DropTurn,
    /// Drop the turn only if the model never got to act in it.
    DropUnstarted,
    KeepInput,
}

/// The policy an entry sets for its turn, if it records a cancellation.
fn policy_of(entry: &HistoryEntry) -> Option<Policy> {
    if entry.kind.trim() != "metadata" {
        return None;
    }
    let metadata: Metadata = entry.payload_as()?;
    if metadata.kind.trim() != "control" || metadata.text("status") != "canceled" {
        return None;
    }
    let superseded = metadata
        .text("reason")
        .to_lowercase()
        .contains("superseded by newer request");
    Some(match metadata.text("replay_policy") {
        "drop_turn" if !superseded => Policy::DropTurn,
        "keep_stable_input" => Policy::KeepInput,
        "drop_turn" | "drop_unstarted_turn" => Policy::DropUnstarted,
        _ if superseded => Policy::DropUnstarted,
        _ => Policy::KeepInput,
    })
}

/// The entries the model should still see.
pub fn without_canceled_turns(entries: &[HistoryEntry]) -> Cow<'_, [HistoryEntry]> {
    let mut policies = HashMap::new();
    for entry in entries.iter().filter(|entry| entry.turn_seq > 0) {
        if let Some(policy) = policy_of(entry) {
            if policy == Policy::DropTurn {
                policies.insert(entry.turn_seq, policy);
            } else {
                policies.entry(entry.turn_seq).or_insert(policy);
            }
        }
    }
    if policies.is_empty() {
        return Cow::Borrowed(entries);
    }
    let acted: HashSet<i64> = entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.kind.trim(),
                "model_message" | "assistant_text" | "tool_call" | "tool_result"
            )
        })
        .map(|entry| entry.turn_seq)
        .collect();
    let kept = entries.iter().filter(|entry| {
        let Some(&policy) = policies.get(&entry.turn_seq) else {
            return true;
        };
        let dropped = match policy {
            Policy::DropTurn => true,
            Policy::DropUnstarted => !acted.contains(&entry.turn_seq),
            Policy::KeepInput => false,
        };
        !dropped
            && matches!(
                entry.kind.trim(),
                "request_context" | "user_message" | "prompt_context"
            )
    });
    Cow::Owned(kept.cloned().collect())
}
