//! Whether one turn's tool calls and results pair up, before the turn is
//! kept in a projection (Go `validateContextProjectionTurnToolChain`).

use std::collections::HashSet;

use crate::compaction_entries::{entry_tool_call_id, result_has_tool_call};
use crate::history::HistoryEntry;

/// Why the turn's tool chain is broken, or an empty text when it is whole.
/// Where several calls have no result, Go names whichever its map yields
/// first; this names the earliest.
pub fn validate_turn_tool_chain(entries: &[HistoryEntry]) -> String {
    if entries.is_empty() {
        return "turn is empty".into();
    }
    let mut calls: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut results: HashSet<String> = HashSet::new();
    let mut request_id = String::new();
    for entry in entries {
        let entry_request_id = entry.request_id.trim();
        if !entry_request_id.is_empty() {
            if request_id.is_empty() {
                request_id = entry_request_id.to_string();
            } else if entry_request_id != request_id {
                return format!(
                    "mixed request ids {} and {}",
                    crate::go_fmt::quoted(&request_id),
                    crate::go_fmt::quoted(entry_request_id)
                );
            }
        }
        match entry.kind.trim() {
            "tool_call" => {
                let id = entry_tool_call_id(entry);
                if id.is_empty() {
                    return "tool call is missing an id".into();
                }
                if known.contains(&id) {
                    return format!("duplicate tool call id {}", crate::go_fmt::quoted(&id));
                }
                known.insert(id.clone());
                calls.push(id);
            }
            "tool_result" => {
                let id = entry_tool_call_id(entry);
                if id.is_empty() {
                    return "tool result is missing a call id".into();
                }
                if results.contains(&id) {
                    return format!(
                        "duplicate tool result for call {}",
                        crate::go_fmt::quoted(&id)
                    );
                }
                if !known.contains(&id) {
                    if !result_has_tool_call(entry).unwrap_or(false) {
                        return format!(
                            "orphan tool result for call {}",
                            crate::go_fmt::quoted(&id)
                        );
                    }
                    known.insert(id.clone());
                    calls.push(id.clone());
                }
                results.insert(id);
            }
            _ => {}
        }
    }
    for id in &calls {
        if !results.contains(id) {
            return format!(
                "incomplete tool chain for call {}",
                crate::go_fmt::quoted(id)
            );
        }
    }
    String::new()
}
