//! Replays recorded run-rewind decisions and compares them with Go.

use cursor_backend::history::HistoryEntry;
use cursor_backend::rewind::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[derive(serde::Deserialize)]
struct Line {
    #[serde(default)]
    entries: Option<Vec<HistoryEntry>>,
}

#[test]
fn matches_go() {
    let (mut rows, mut applied) = (0, 0);
    for line in include_str!("golden/rewind.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if s(&row["kind"]) == "imported" {
            let imported: Vec<Vec<u8>> = vec![vec![1], vec![2], vec![3], vec![4]];
            let count = row["count"].as_i64().unwrap();
            let got = imported_turn_prefix(
                &imported,
                row["target"].as_i64().unwrap(),
                (count >= 0).then_some(count as usize),
            );
            assert_eq!(got.len() as u64, row["out"].as_u64().unwrap(), "{line}");
            continue;
        }
        let entries = serde_json::from_str::<Line>(line)
            .unwrap()
            .entries
            .unwrap_or_default();
        let count = row["count"].as_i64().unwrap();
        let input = Input {
            kind: s(&row["intent_kind"]),
            prewarm: row["prewarm"].as_bool().unwrap(),
            has_user_message: row["has_msg"].as_bool().unwrap(),
            message_id: s(&row["msg"]),
            user_message_action: row["action"].as_bool().unwrap(),
            client_turn_count: (count >= 0).then_some(count as usize),
        };
        let conversation = row["has_conv"]
            .as_bool()
            .unwrap()
            .then(|| (entries.as_slice(), row["next"].as_i64().unwrap()));
        let got = decide(&input, conversation);
        let want = &row["d"];
        assert_eq!(
            got.evaluated,
            want["evaluated"].as_bool().unwrap(),
            "{line}"
        );
        assert_eq!(got.apply, want["apply"].as_bool().unwrap(), "{line}");
        assert_eq!(got.reason, s(&want["reason"]), "{line}");
        assert_eq!(got.skip_reason, s(&want["skip"]), "{line}");
        assert_eq!(got.incoming_message_id, s(&want["incoming"]), "{line}");
        assert_eq!(
            got.has_client_turn_count,
            want["has_count"].as_bool().unwrap()
        );
        assert_eq!(
            got.client_turn_count as i64,
            want["count"].as_i64().unwrap()
        );
        assert_eq!(
            got.server_tail_turn_seq,
            want["tail"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(
            got.server_next_turn_seq,
            want["next"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(
            got.target_turn_seq,
            want["target_turn"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(
            got.target_entry_seq,
            want["target_entry"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(got.target_request_id, s(&want["target_req"]), "{line}");
        assert_eq!(
            got.match_count as i64,
            want["matches"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(
            got.dropped_entry_count as i64,
            want["dropped"].as_i64().unwrap()
        );
        assert_eq!(
            got.dropped_turn_count as i64,
            want["dropped_turns"].as_i64().unwrap()
        );
        assert_eq!(
            got.dropped_seq_start,
            want["start"].as_i64().unwrap(),
            "{line}"
        );
        assert_eq!(got.dropped_seq_end, want["end"].as_i64().unwrap(), "{line}");
        let prefix: Vec<i64> = want["prefix"]
            .as_array()
            .map(|items| items.iter().map(|v| v.as_i64().unwrap()).collect())
            .unwrap_or_default();
        assert_eq!(got.prefix_seqs, prefix, "{line}");
        applied += got.apply as usize;
    }
    assert_eq!(rows, 3064);
    assert!(applied > 300);
}

#[test]
fn transcripts_folder_is_normalised() {
    use cursor_backend::rewind::normalize_agent_transcripts_folder as n;
    // Like Go's `filepath`, what counts as absolute depends on the platform.
    let (root, sep) = if cfg!(windows) {
        ("C:\\", "\\")
    } else {
        ("/", "/")
    };
    let p = |tail: &str| format!("{root}{}", tail.replace('/', sep));
    assert_eq!(n(""), "");
    assert_eq!(n("  "), "");
    assert_eq!(n("relative/agent-transcripts"), "");
    assert_eq!(n(&p("home/u/other")), "");
    assert_eq!(
        n(&p("home/u/agent-transcripts")),
        p("home/u/agent-transcripts")
    );
    assert_eq!(
        n(&format!(" {} ", p("home/u/x/../agent-transcripts/"))),
        p("home/u/agent-transcripts")
    );
    assert_eq!(n(&p("agent-transcripts/sub")), "");
}

// ---- applying the decision (Go `applyRunRewindToConversation`) ----

use cursor_backend::history::ConversationFile;

fn entry(seq: i64, turn: i64, request: &str, kind: &str) -> HistoryEntry {
    HistoryEntry {
        seq,
        turn_seq: turn,
        request_id: request.into(),
        kind: kind.into(),
        ..HistoryEntry::default()
    }
}

fn conversation_with(entries: Vec<HistoryEntry>) -> ConversationFile {
    let mut conversation = ConversationFile {
        entries,
        ..Default::default()
    };
    conversation.next_entry_seq = 8;
    conversation.next_turn_seq = 5;
    conversation.token_details_used_tokens = 500;
    conversation.usage_anchor_tokens = 300;
    conversation.usage_anchor_message_count = 4;
    conversation.auto_compaction_pending = true;
    conversation.auto_compaction_prompt_tokens = 100;
    conversation.imported_turn_ids = vec![vec![1], vec![2], vec![3], vec![4]];
    conversation
}

fn applying_decision(target_turn: i64) -> Decision {
    Decision {
        evaluated: true,
        apply: true,
        target_turn_seq: target_turn,
        ..Decision::default()
    }
}

#[test]
fn a_decision_that_does_not_apply_leaves_the_conversation_untouched() {
    let mut conversation = conversation_with(vec![entry(1, 1, "r1", "user_message")]);
    let snapshot = conversation.entries.clone();
    apply_to_conversation(
        &mut conversation,
        &Decision::default(),
        vec![entry(0, 0, "r9", "user_message")],
        "r9",
        9,
    );
    assert_eq!(conversation.entries.len(), snapshot.len());
    assert_eq!(conversation.usage_anchor_tokens, 300);
}

#[test]
fn the_history_is_cut_to_the_prefix_and_the_replacement_appended() {
    let mut conversation = conversation_with(vec![
        entry(1, 1, "r1", "user_message"),
        entry(3, 1, "r1", "assistant_text"),
        entry(4, 2, "r2", "user_message"),
        entry(6, 3, "r3", "user_message"),
    ]);
    apply_to_conversation(
        &mut conversation,
        &applying_decision(2),
        vec![entry(0, 2, "r9", "user_message")],
        "r9",
        2,
    );
    let kinds: Vec<&str> = conversation
        .entries
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        vec!["user_message", "assistant_text", "user_message"]
    );
    // The prefix keeps its original sequence numbers; the replacement is
    // numbered past them, as Go's appendEntriesInPlace does.
    assert_eq!(conversation.entries[0].seq, 1);
    assert_eq!(conversation.entries[1].seq, 3);
    assert_eq!(conversation.entries[2].seq, 4);
    assert!(conversation.next_entry_seq >= 5);
    // The replacement turn is the highest now.
    assert_eq!(conversation.entries[2].turn_seq, 2);
}

#[test]
fn anchors_and_compaction_are_cleared_and_the_loop_is_derived() {
    let mut conversation = conversation_with(vec![
        entry(1, 1, "r1", "user_message"),
        entry(4, 2, "r2", "user_message"),
    ]);
    apply_to_conversation(
        &mut conversation,
        &applying_decision(2),
        vec![entry(0, 2, "r9", "user_message")],
        "r9",
        2,
    );
    assert_eq!(conversation.token_details_used_tokens, 0);
    assert_eq!(conversation.usage_anchor_tokens, 0);
    assert_eq!(conversation.usage_anchor_message_count, 0);
    assert!(!conversation.auto_compaction_pending);
    assert_eq!(conversation.auto_compaction_prompt_tokens, 0);
    assert!(conversation.latest_request_prefix.is_none());
    assert!(conversation.last_provider_call.is_none());
    // The loop state is derived from the rewritten history: the current
    // request is the replacement turn's.
    assert_eq!(conversation.current_request_id, "r9");
    assert_eq!(conversation.current_turn_seq, 2);
    assert_eq!(conversation.current_loop_id, "2:r9");
}

#[test]
fn the_imported_turn_ids_follow_the_rewind_prefix() {
    let mut conversation = conversation_with(vec![
        entry(1, 1, "r1", "user_message"),
        entry(4, 3, "r3", "user_message"),
    ]);
    let mut decision = applying_decision(3);
    decision.has_client_turn_count = true;
    decision.client_turn_count = 2;
    apply_to_conversation(&mut conversation, &decision, vec![], "r9", 3);
    // With the client counting two turns, two imported ids stay.
    assert_eq!(conversation.imported_turn_ids.len(), 2);
}
