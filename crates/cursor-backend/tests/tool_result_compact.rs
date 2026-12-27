//! `compactActiveTurnToolResultsForBudget` against the rules Go spells
//! out in tool_result_replay_truncation.go.

use cursor_backend::history::{ConversationFile, HistoryEntry};
use cursor_backend::model::types::{Message, StreamRequest};
use cursor_backend::tool_result_replay::*;

fn tool_result_entry(turn_seq: i64, request_id: &str, tool_call_id: &str) -> HistoryEntry {
    HistoryEntry {
        kind: "tool_result".into(),
        turn_seq,
        request_id: request_id.into(),
        tool_call_id: tool_call_id.into(),
        payload: serde_json::value::RawValue::from_string(
            serde_json::json!({"tool_call_id": tool_call_id}).to_string(),
        )
        .ok(),
        ..Default::default()
    }
}

fn tool_message(tool_call_id: &str, name: &str, bytes: usize) -> Message {
    Message {
        role: "tool".into(),
        tool_call_id: tool_call_id.into(),
        name: name.into(),
        content: "x".repeat(bytes),
        ..Default::default()
    }
}

fn request(messages: Vec<Message>) -> StreamRequest {
    StreamRequest {
        stable_message_count: 1,
        messages,
        ..Default::default()
    }
}

fn conversation(entries: Vec<HistoryEntry>) -> ConversationFile {
    ConversationFile {
        current_turn_seq: 3,
        current_request_id: "req".into(),
        entries,
        ..Default::default()
    }
}

#[test]
fn a_prompt_within_budget_is_untouched() {
    let compiled = request(vec![
        Message {
            role: "system".into(),
            content: "sys".into(),
            ..Default::default()
        },
        tool_message("a", "Shell", 10_000),
    ]);
    let conversation = conversation(vec![
        tool_result_entry(3, "req", "a"),
        tool_result_entry(3, "req", "b"),
    ]);
    let before = compiled.messages[1].content.len();
    let (projected, stats, fits) =
        compact_active_turn_tool_results_for_budget(Some(&conversation), &compiled, i64::MAX / 2);
    assert!(fits);
    assert_eq!(projected.messages[1].content.len(), before);
    assert_eq!(stats.shortened_results + stats.omitted_results, 0);
}

#[test]
fn fewer_than_two_results_in_the_turn_cannot_compact() {
    let compiled = request(vec![tool_message("a", "Shell", 10_000)]);
    let conversation = conversation(vec![tool_result_entry(3, "req", "a")]);
    let (_, stats, fits) =
        compact_active_turn_tool_results_for_budget(Some(&conversation), &compiled, 1);
    assert!(!fits);
    assert_eq!(stats.shortened_results + stats.omitted_results, 0);
}

#[test]
fn the_latest_result_is_preserved_and_the_older_one_shortened() {
    let compiled = request(vec![
        Message {
            role: "system".into(),
            content: "sys".into(),
            ..Default::default()
        },
        tool_message("old", "Shell", 20_000),
        tool_message("new", "Shell", 20_000),
    ]);
    let conversation = conversation(vec![
        tool_result_entry(3, "req", "old"),
        tool_result_entry(3, "req", "new"),
    ]);
    // A budget the full prompt can never meet, forcing both passes.
    let (projected, stats, _) =
        compact_active_turn_tool_results_for_budget(Some(&conversation), &compiled, 1);
    assert_eq!(stats.latest_tool_call_id, "new");
    let new_message = &projected.messages[2];
    assert_eq!(
        new_message.content.len(),
        20_000,
        "the newest completed result is never rewritten"
    );
    let old_message = &projected.messages[1];
    assert!(
        old_message
            .content
            .contains("result omitted from the active-turn provider view"),
        "pass two ends with the omission notice, got: {}",
        &old_message.content[..old_message.content.len().min(120)]
    );
    assert!(old_message.content.contains("tool_call_id=old"));
    assert!(old_message.content.contains("original_bytes=20000"));
    assert_eq!(stats.omitted_results, 1);
    // The rewrite drops the stable replay boundary to the mutated index.
    assert_eq!(projected.stable_message_count, 1);
}

#[test]
fn pass_one_stops_as_soon_as_the_budget_is_met() {
    // Two older results; the first truncation already fits, so the second
    // is never touched and pass two never runs.
    let compiled = request(vec![
        Message {
            role: "system".into(),
            content: "s".into(),
            ..Default::default()
        },
        tool_message("one", "Shell", 20_000),
        tool_message("two", "Shell", 20_000),
        tool_message("new", "Shell", 100),
    ]);
    let conversation = conversation(vec![
        tool_result_entry(3, "req", "one"),
        tool_result_entry(3, "req", "two"),
        tool_result_entry(3, "req", "new"),
    ]);
    // The estimate of one message of 20k chars is roughly 6.7k tokens;
    // cutting it to 4 KiB saves about 5.3k. Pick a budget between.
    let full = cursor_backend::compaction::estimate_prompt_tokens(&compiled.messages, &[]);
    let budget = full - 4_000;
    let (projected, stats, fits) =
        compact_active_turn_tool_results_for_budget(Some(&conversation), &compiled, budget);
    assert_eq!(stats.shortened_results, 1, "one truncation was enough");
    assert_eq!(stats.omitted_results, 0);
    assert!(fits);
    assert_eq!(
        projected.messages[2].content.len(),
        20_000,
        "the second older result is untouched once the budget is met"
    );
    assert!(
        projected.messages[1].content.len() <= ACTIVE_TURN_EMERGENCY_REPLAY_LIMIT + 200,
        "the first is cut to the emergency limit"
    );
}

#[test]
fn results_of_other_turns_are_not_candidates() {
    let compiled = request(vec![
        Message {
            role: "system".into(),
            content: "s".into(),
            ..Default::default()
        },
        tool_message("ancient", "Shell", 20_000),
        tool_message("new", "Shell", 100),
    ]);
    // `ancient` belongs to turn 2 — only `new` is in the active turn.
    let conversation = conversation(vec![
        tool_result_entry(2, "req", "ancient"),
        tool_result_entry(3, "req", "new"),
        tool_result_entry(3, "req", "other"),
    ]);
    let (projected, stats, _) =
        compact_active_turn_tool_results_for_budget(Some(&conversation), &compiled, 1);
    assert_eq!(
        projected.messages[1].content.len(),
        20_000,
        "another turn's result is never rewritten"
    );
    // `new` is in the active turn and is not the latest — the omission
    // falls on it alone.
    assert_eq!(stats.omitted_results, 1);
    assert!(projected.messages[2].content.contains("tool_call_id=new"));
}
