//! Writing a turn's history to disk a little after it changes, not on every
//! change (Go `checkpoint_persist.go`).

use std::time::Duration;

use crate::history::{ConversationFile, HistoryEntry};

/// How long after the last change the history is written.
pub const PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);

/// The highest entry number; zero for none.
pub fn max_entry_seq(entries: &[HistoryEntry]) -> i64 {
    entries.iter().map(|entry| entry.seq).fold(0, i64::max)
}

/// The entries numbered above what was written last.
pub fn unsaved(entries: &[HistoryEntry], last_persisted: i64) -> Vec<HistoryEntry> {
    entries
        .iter()
        .filter(|entry| entry.seq > last_persisted)
        .cloned()
        .collect()
}

/// The entries without their numbers, so that they are numbered again where
/// they are put.
pub fn reset_entry_sequences(entries: &[HistoryEntry]) -> Vec<HistoryEntry> {
    entries
        .iter()
        .map(|entry| HistoryEntry {
            seq: 0,
            ..entry.clone()
        })
        .collect()
}

/// Takes in what the disk now holds after a write.
///
/// Tools that run in the background can add to the history themselves, so
/// the file may hold more than was written. If so, what the disk holds wins,
/// and what was added to the live history after the snapshot was taken is put
/// after it, numbered again. Returns whether the disk's version was taken.
pub fn adopt_persisted(
    live: &mut ConversationFile,
    snapshot_len: usize,
    persisted: &ConversationFile,
) -> bool {
    if persisted.entries.len() <= snapshot_len || live.entries.len() < snapshot_len {
        return false;
    }
    let late = live.entries.split_off(snapshot_len);
    live.entries = persisted.entries.clone();
    live.context_version = persisted.context_version;
    live.next_entry_seq = persisted.next_entry_seq;
    live.next_turn_seq = live.next_turn_seq.max(persisted.next_turn_seq);
    if !late.is_empty() {
        live.append(reset_entry_sequences(&late));
    }
    true
}
