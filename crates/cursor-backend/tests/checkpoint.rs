//! Sending a checkpoint once the client has its blobs: the parts Go ran
//! without a service are compared with what it recorded; the rest is written
//! out from `blob_sync.go`.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use cursor_backend::checkpoint::{
    Answer, BLOB_CACHE_IDLE_TTL, BLOB_CACHE_MAX_CONVERSATIONS, BLOB_WRITE_TIMEOUT, BlobCache,
    BlobSync, BlobWrite, Queued, TerminalAction, Timeout, hex,
};
use cursor_backend::turn::PendingCompletion;
use serde_json::Value;

fn action(kind: u64, message: &str) -> TerminalAction {
    match kind {
        0 => TerminalAction::None,
        1 => TerminalAction::Complete(Box::new(PendingCompletion {
            model_call_id: message.into(),
            ..PendingCompletion::default()
        })),
        _ => TerminalAction::Cancel(message.into()),
    }
}

fn tag(action: &TerminalAction) -> &str {
    match action {
        TerminalAction::None => "",
        TerminalAction::Complete(done) => &done.model_call_id,
        TerminalAction::Cancel(message) => message,
    }
}

#[test]
fn checkpoint_decisions_match_go() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let mut rows = 0;
    for line in include_str!("golden/checkpoint.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("keeps").is_some() {
            let merged = TerminalAction::merged(
                action(row["current"].as_u64().unwrap(), "cur"),
                action(row["incoming"].as_u64().unwrap(), "inc"),
            );
            let keeps = if tag(&merged) == "inc" {
                "incoming"
            } else {
                "current"
            };
            assert_eq!(keeps, row["keeps"].as_str().unwrap(), "{row}");
        } else if row.get("cancelMessage").is_some() {
            let got = TerminalAction::cancellation(row["cancelMessage"].as_str().unwrap());
            assert_eq!(tag(&got), row["message"].as_str().unwrap(), "{row}");
            assert!(matches!(got, TerminalAction::Cancel(_)));
        } else {
            let mut whole = BlobCache::default();
            for entry in row["entries"].as_array().unwrap() {
                let id = entry["id"].as_str().unwrap();
                let age = Duration::from_millis(entry["age"].as_u64().unwrap());
                whole.insert_at(id, now - age);
            }
            whole.prune(now);
            let kept: Vec<&str> = row["kept"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap())
                .collect();
            assert_eq!(whole.conversations(), kept, "{row}");
        }
    }
    assert_eq!(rows, 213);
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

#[test]
fn the_limits_are_go_s() {
    assert_eq!(BLOB_WRITE_TIMEOUT, Duration::from_secs(10));
    assert_eq!(BLOB_CACHE_IDLE_TTL, Duration::from_secs(21_600));
    assert_eq!(BLOB_CACHE_MAX_CONVERSATIONS, 256);
}

#[test]
fn confirmed_blobs_are_remembered_per_conversation_and_use_keeps_them() {
    let mut cache = BlobCache::default();
    cache.confirm(" c ", b"a", at(1000));
    assert!(cache.confirmed("c", b"a", at(1000)));
    assert!(!cache.confirmed("c", b"b", at(1000)));
    assert!(!cache.confirmed("d", b"a", at(1000)));
    assert!(!cache.confirmed("c", b"", at(1000)));
    cache.confirm("c", b"", at(1000));
    assert!(!cache.confirmed("c", b"", at(1000)));

    // Asking counts as use, so the conversation outlives the idle limit.
    let hour = 3600;
    assert!(cache.confirmed("c", b"a", at(1000 + 5 * hour)));
    cache.confirm("other", b"x", at(1000 + 10 * hour));
    assert!(cache.conversations().contains(&"c"));
    cache.confirm("other", b"y", at(1000 + 12 * hour));
    assert_eq!(cache.conversations(), ["other"]);
}

#[test]
fn a_cancel_is_never_undone_and_a_later_finish_wins() {
    let finish = |tag: &str| action(1, tag);
    let cancel = |tag: &str| action(2, tag);
    assert_eq!(
        TerminalAction::merged(cancel("a"), finish("b")),
        cancel("a")
    );
    assert_eq!(
        TerminalAction::merged(finish("a"), cancel("b")),
        cancel("b")
    );
    assert_eq!(
        TerminalAction::merged(cancel("a"), cancel("b")),
        cancel("b")
    );
    assert_eq!(
        TerminalAction::merged(finish("a"), finish("b")),
        finish("b")
    );
    assert_eq!(
        TerminalAction::merged(finish("a"), action(0, "")),
        finish("a")
    );
    assert_eq!(
        TerminalAction::merged(action(0, ""), action(0, "")),
        action(0, "")
    );
    assert_eq!(
        TerminalAction::completion(Some(&PendingCompletion::default())),
        TerminalAction::Complete(Box::default())
    );
    assert_eq!(TerminalAction::completion(None), TerminalAction::None);
    assert!(TerminalAction::None.is_none() && !cancel("").is_none());
}

fn write_ids(queued: &Queued) -> Vec<(u32, usize)> {
    queued
        .writes
        .iter()
        .map(|BlobWrite { request_id, index }| (*request_id, *index))
        .collect()
}

#[test]
fn only_blobs_the_client_may_lack_are_written() {
    let mut sync = BlobSync::<&str>::default();
    let known: HashSet<&[u8]> = [b"k".as_slice()].into();
    let ids: [&[u8]; 4] = [b"k", b"a", b"", b"b"];
    let queued = sync.queue("s1", &ids, TerminalAction::None, |id| known.contains(id));
    assert_eq!(write_ids(&queued), [(1, 1), (2, 3)]);
    assert!(!queued.checkpointing);
    let pending = sync.pending().unwrap();
    assert_eq!(pending.revision, 1);
    assert_eq!(pending.required.len(), 3, "the empty id names nothing");

    // A second checkpoint does not write what is on its way.
    let ids: [&[u8]; 2] = [b"a", b"c"];
    let queued = sync.queue("s2", &ids, action(2, "stop"), |_| false);
    assert_eq!(write_ids(&queued), [(3, 1)]);
    assert!(queued.checkpointing);
    assert_eq!(sync.pending().unwrap().state, "s2");
    assert_eq!(sync.pending().unwrap().revision, 2);
    // What the new checkpoint does not name is no longer waited for.
    assert_eq!(sync.waiting_writes(), 2);
    assert_eq!(sync.answered(2, None), Answer::Unknown);
    assert_eq!(
        sync.answered(1, None),
        Answer::Stored { key: b"a".to_vec() }
    );
}

#[test]
fn a_later_checkpoint_keeps_an_earlier_cancel() {
    let mut sync = BlobSync::<u8>::default();
    sync.queue(1, &[], action(2, "stop"), |_| false);
    let queued = sync.queue(2, &[], action(1, "done"), |_| false);
    assert!(queued.checkpointing);
    assert_eq!(sync.pending().unwrap().terminal, action(2, "stop"));
}

#[test]
fn answers_to_writes_are_told_apart() {
    let mut sync = BlobSync::<u8>::default();
    let ids: [&[u8]; 2] = [&[0xab, 0x01], b"b"];
    sync.queue(1, &ids, TerminalAction::None, |_| false);
    assert_eq!(sync.answered(9, None), Answer::Unknown);
    assert_eq!(
        sync.answered(1, Some("  ")),
        Answer::Abandon {
            cause: "write checkpoint blob ab01: client blob store rejected write".into()
        }
    );
    assert_eq!(
        sync.answered(2, Some(" full ")),
        Answer::Abandon {
            cause: "write checkpoint blob 62: full".into()
        }
    );
    assert_eq!(hex(&[0, 255]), "00ff");

    // A refusal for a blob no checkpoint needs is no reason to give up.
    let mut sync = BlobSync::<u8>::default();
    sync.queue(1, &[b"a".as_slice()], TerminalAction::None, |_| false);
    sync.abandon();
    assert_eq!(sync.answered(1, Some("no")), Answer::Unknown);
    let mut sync = BlobSync::<u8>::default();
    sync.queue(1, &[b"a".as_slice()], TerminalAction::None, |_| false);
    sync.take_ready(|_| true);
    assert_eq!(sync.answered(1, Some("no")), Answer::Refused);
}

#[test]
fn a_checkpoint_goes_when_all_its_blobs_are_confirmed() {
    let mut sync = BlobSync::<u8>::default();
    assert!(sync.take_ready(|_| true).is_none());
    let ids: [&[u8]; 2] = [b"a", b"b"];
    sync.queue(7, &ids, TerminalAction::None, |_| false);
    assert!(sync.take_ready(|id| id == b"a").is_none());
    assert!(sync.pending().is_some());
    let ready = sync.take_ready(|_| true).unwrap();
    assert_eq!(ready.state, 7);
    assert!(sync.pending().is_none());
}

#[test]
fn giving_up_forgets_everything_and_timing_out_says_how_many() {
    let mut sync = BlobSync::<u8>::default();
    assert_eq!(sync.timed_out(), Timeout::Check);
    let ids: [&[u8]; 2] = [b"a", b"b"];
    sync.queue(7, &ids, TerminalAction::None, |_| false);
    assert_eq!(
        sync.timed_out(),
        Timeout::Abandon {
            cause: "2 checkpoint blob writes timed out".into()
        }
    );
    assert_eq!(sync.abandon().unwrap().state, 7);
    assert_eq!(sync.waiting_writes(), 0);
    assert!(sync.abandon().is_none());
    // The same blob can be written again afterwards.
    let queued = sync.queue(8, &ids, TerminalAction::None, |_| false);
    assert_eq!(queued.writes.len(), 2);
}

#[test]
fn a_conversation_id_is_matched_without_its_padding() {
    let mut cache = BlobCache::default();
    cache.confirm("c", b"a", at(10));
    assert!(cache.confirmed("  c ", b"a", at(10)));
}

#[test]
fn confirming_again_renews_the_conversation() {
    let hour = 3600;
    let mut cache = BlobCache::default();
    cache.confirm("c", b"a", at(1000));
    cache.confirm("c", b"b", at(1000 + 5 * hour));
    cache.confirm("other", b"x", at(1000 + 7 * hour));
    assert_eq!(cache.conversations(), ["c", "other"]);
}

#[test]
fn a_blob_dropped_or_answered_can_be_written_again() {
    let a: [&[u8]; 1] = [b"a"];
    let b: [&[u8]; 1] = [b"b"];
    let mut sync = BlobSync::<u8>::default();
    sync.queue(1, &a, TerminalAction::None, |_| false);
    sync.queue(2, &b, TerminalAction::None, |_| false);
    let again = sync.queue(3, &a, TerminalAction::None, |_| false);
    assert_eq!(again.writes.len(), 1, "a was dropped, not still on its way");

    let mut sync = BlobSync::<u8>::default();
    let queued = sync.queue(1, &a, TerminalAction::None, |_| false);
    sync.answered(queued.writes[0].request_id, Some("no"));
    let again = sync.queue(2, &a, TerminalAction::None, |_| false);
    assert_eq!(again.writes.len(), 1, "an answered write is not on its way");
}
