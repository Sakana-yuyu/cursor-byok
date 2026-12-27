//! Writing history after a pause, written out from Go's
//! `checkpoint_persist.go`.

use std::time::Duration;

use cursor_backend::checkpoint_persist::{
    PERSIST_DEBOUNCE, adopt_persisted, max_entry_seq, reset_entry_sequences, unsaved,
};
use cursor_backend::history::{ConversationFile, HistoryEntry};

fn entry(seq: i64, turn_seq: i64) -> HistoryEntry {
    HistoryEntry {
        seq,
        turn_seq,
        request_id: format!("r{seq}"),
        ..HistoryEntry::default()
    }
}

fn file(entries: Vec<HistoryEntry>, next_entry: i64, next_turn: i64) -> ConversationFile {
    ConversationFile {
        entries,
        next_entry_seq: next_entry,
        next_turn_seq: next_turn,
        ..ConversationFile::default()
    }
}

#[test]
fn the_pause_is_a_quarter_second() {
    assert_eq!(PERSIST_DEBOUNCE, Duration::from_millis(250));
}

#[test]
fn what_was_not_written_is_what_is_numbered_higher() {
    let entries = [entry(3, 1), entry(1, 1), entry(5, 2), entry(4, 1)];
    assert_eq!(max_entry_seq(&entries), 5);
    assert_eq!(max_entry_seq(&[]), 0);
    assert_eq!(max_entry_seq(&[entry(-2, 0)]), 0);
    let seqs: Vec<i64> = unsaved(&entries, 3).iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [5, 4]);
    assert!(unsaved(&entries, 5).is_empty());
    assert_eq!(unsaved(&entries, 0).len(), 4);
}

#[test]
fn numbers_are_cleared_and_nothing_else() {
    let reset = reset_entry_sequences(&[entry(3, 1), entry(4, 2)]);
    assert_eq!(reset.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 0]);
    assert_eq!(reset[1].request_id, "r4");
    assert_eq!(reset[1].turn_seq, 2);
    assert!(reset_entry_sequences(&[]).is_empty());
}

#[test]
fn the_disk_wins_and_late_entries_follow_it() {
    let mut live = file(
        vec![entry(1, 1), entry(2, 1), entry(3, 2), entry(4, 5)],
        5,
        3,
    );
    // The snapshot had two entries; the disk has a third written by a
    // background tool.
    let disk = file(vec![entry(1, 1), entry(2, 1), entry(3, 1)], 4, 2);
    assert!(adopt_persisted(&mut live, 2, &disk));
    let seqs: Vec<i64> = live.entries.iter().map(|e| e.seq).collect();
    assert_eq!(
        seqs,
        [1, 2, 3, 4, 5],
        "the two late ones are numbered after"
    );
    assert_eq!(live.entries[3].request_id, "r3");
    assert_eq!(live.entries[4].request_id, "r4");
    assert_eq!(live.next_entry_seq, 6);
    assert_eq!(live.next_turn_seq, 6, "the late turn 5 raises it");
}

#[test]
fn nothing_changes_if_the_disk_has_no_more() {
    let mut live = file(vec![entry(1, 1), entry(2, 1)], 3, 2);
    let disk = file(vec![entry(1, 1), entry(2, 1)], 3, 2);
    assert!(!adopt_persisted(&mut live, 2, &disk));
    assert_eq!(live.entries.len(), 2);
    let mut shrunk = file(vec![entry(1, 1)], 2, 2);
    let more = file(vec![entry(1, 1), entry(2, 1), entry(3, 1)], 4, 2);
    assert!(
        !adopt_persisted(&mut shrunk, 2, &more),
        "the live history lost entries"
    );
}

#[test]
fn without_late_entries_the_disk_is_taken_as_it_is() {
    let mut live = file(vec![entry(1, 1)], 2, 9);
    live.context_version = 1;
    let mut disk = file(vec![entry(1, 1), entry(2, 1)], 3, 2);
    disk.context_version = 2;
    assert!(adopt_persisted(&mut live, 1, &disk));
    assert_eq!(live.entries.len(), 2);
    assert_eq!((live.context_version, live.next_entry_seq), (2, 3));
    assert_eq!(live.next_turn_seq, 9, "never lowered");
}

#[test]
fn the_turn_counter_is_raised_to_the_disks() {
    let mut live = file(vec![entry(1, 1)], 2, 2);
    let disk = file(vec![entry(1, 1), entry(2, 6)], 3, 7);
    assert!(adopt_persisted(&mut live, 1, &disk));
    assert_eq!(live.next_turn_seq, 7);
}
