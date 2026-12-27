//! What compaction writes into the history, against what Go's
//! `compaction_algorithms.go` and `compaction_entries.go` did.

use base64::Engine as _;
use cursor_backend::compaction_entries::{
    LegacyRequest, Plan, TurnSummary, apply, candidates, conversation_summary_bytes,
    existing_summary_text, failed_entry, fallback_summary, latest_completed_tool_call_id,
    legacy_plan, preserved_current_turn_entries, preserved_indexes, request_entry,
    rewrite_tool_result_entry, summary_entry, validate_candidate_budget,
};
use cursor_backend::history::{ConversationFile, HistoryEntry};
use serde_json::Value;

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

fn entry(row: &Value) -> HistoryEntry {
    let payload = text(&row["payload"]);
    HistoryEntry {
        seq: row["seq"].as_i64().unwrap_or(0),
        turn_seq: row["turn_seq"].as_i64().unwrap_or(0),
        request_id: text(&row["request_id"]),
        role: text(&row["role"]),
        kind: text(&row["kind"]),
        tool_call_id: text(&row["tool_call_id"]),
        payload: (!payload.is_empty())
            .then(|| serde_json::value::RawValue::from_string(payload).unwrap()),
        ..HistoryEntry::default()
    }
}

fn entries(rows: &Value) -> Vec<HistoryEntry> {
    rows.as_array().unwrap().iter().map(entry).collect()
}

fn payload(entry: &HistoryEntry) -> String {
    entry
        .payload
        .as_ref()
        .map_or(String::new(), |raw| raw.get().to_owned())
}

fn same_entry(ours: &HistoryEntry, golden: &Value, context: &str) {
    assert_eq!(ours.kind, text(&golden["kind"]), "{context} kind");
    assert_eq!(
        ours.turn_seq,
        golden["turn_seq"].as_i64().unwrap(),
        "{context} turn"
    );
    assert_eq!(
        ours.request_id,
        text(&golden["request_id"]),
        "{context} request"
    );
    assert_eq!(ours.role, text(&golden["role"]), "{context} role");
    assert_eq!(
        ours.tool_call_id,
        text(&golden["tool_call_id"]),
        "{context} call id"
    );
    assert_eq!(payload(ours), text(&golden["payload"]), "{context} payload");
}

/// protojson spaces its output differently from one build to the next, so
/// the space after `:` and `,` is not compared.
fn plain(text: &str) -> String {
    text.replace(": ", ":").replace(", ", ",")
}

fn plan(row: &Value) -> Plan {
    let turns = row["turns"].as_array().cloned().unwrap_or_default();
    Plan {
        trigger: text(&row["trigger"]),
        context_tokens: row["context_tokens"].as_i64().unwrap(),
        context_window_size: row["context_window_size"].as_i64().unwrap(),
        reserve_tokens: row["reserve_tokens"].as_i64().unwrap(),
        messages_to_compact: row["messages_to_compact"].as_i64().unwrap() as i32,
        compact_turn_count: row["compact_turn_count"].as_i64().unwrap() as i32,
        existing_summary: text(&row["existing_summary"]),
        compacted_turns: turns
            .iter()
            .map(|turn| TurnSummary {
                user_text: text(&turn["UserText"]),
                steps: turn["Steps"]
                    .as_array()
                    .map(|steps| steps.iter().map(text).collect())
                    .unwrap_or_default(),
            })
            .collect(),
        manual_instruction: text(&row["manual_instruction"]),
        request_source: text(&row["request_source"]),
        current_turn_seq: row["current_turn_seq"].as_i64().unwrap(),
        current_request_id: text(&row["current_request_id"]),
        preserve_current_turn_inputs: row["preserve"].as_bool().unwrap(),
        hook_message: text(&row["hook_message"]),
        summary_model_call_id: text(&row["summary_model_call_id"]),
        ..Plan::default()
    }
}

#[test]
fn compaction_entries_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/compaction_entries.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let id = format!("{} {}", text(&row["op"]), row["id"]);
        match text(&row["op"]).as_str() {
            "cand" => {
                let ours = candidates(
                    &entries(&row["entries"]),
                    row["turn"].as_i64().unwrap(),
                    &text(&row["req"]),
                );
                let golden = row["out"].as_array().unwrap();
                assert_eq!(ours.len(), golden.len(), "{id}");
                for (ours, golden) in ours.iter().zip(golden) {
                    assert_eq!(ours.summary.user_text, text(&golden["user"]), "{id}");
                    assert_eq!(
                        ours.replay_count as i64,
                        golden["replay"].as_i64().unwrap(),
                        "{id}"
                    );
                    assert_eq!(
                        ours.estimated_tokens,
                        golden["tokens"].as_i64().unwrap(),
                        "{id}"
                    );
                    let steps = golden["steps"].as_array().cloned().unwrap_or_default();
                    assert_eq!(ours.summary.steps.len(), steps.len(), "{id}");
                    for (ours, golden) in ours.summary.steps.iter().zip(&steps) {
                        assert_eq!(plain(ours), plain(golden.as_str().unwrap()), "{id}");
                    }
                }
            }
            "keep" => {
                let history = entries(&row["entries"]);
                let turn = row["turn"].as_i64().unwrap();
                let request = text(&row["req"]);
                let latest = latest_completed_tool_call_id(&history, turn, &request);
                assert_eq!(latest, text(&row["latest"]), "{id}");
                let mut indexes: Vec<usize> = preserved_indexes(&history, turn, &request, &latest)
                    .into_iter()
                    .collect();
                indexes.sort_unstable();
                let golden: Vec<usize> = row["indexes"]
                    .as_array()
                    .map(|list| list.iter().map(|i| i.as_u64().unwrap() as usize).collect())
                    .unwrap_or_default();
                assert_eq!(indexes, golden, "{id}");
                let plan = Plan {
                    current_turn_seq: turn,
                    current_request_id: request,
                    preserve_current_turn_inputs: true,
                    ..Plan::default()
                };
                let kept = preserved_current_turn_entries(&history, &plan);
                let golden = row["kept"].as_array().unwrap();
                assert_eq!(kept.len(), golden.len(), "{id}");
                for (ours, golden) in kept.iter().zip(golden) {
                    same_entry(ours, golden, &id);
                }
            }
            "rewrite" => {
                let source = entry(&row["entry"]);
                let out = rewrite_tool_result_entry(
                    &source,
                    row["limit"].as_u64().unwrap() as usize,
                    row["minimal"].as_bool().unwrap(),
                );
                assert_eq!(
                    out.is_some(),
                    row["changed"].as_bool().unwrap(),
                    "{id} {}",
                    payload(&source).chars().take(200).collect::<String>()
                );
                if let Some(out) = out {
                    assert_eq!(payload(&out), text(&row["out"]), "{id}");
                }
            }
            "plan" => {
                let nil_plan = row["nil_plan"].as_bool().unwrap();
                let plan = plan(&row["plan"]);
                let target = (!nil_plan).then_some(&plan);
                assert_eq!(fallback_summary(target), text(&row["fallback"]), "{id}");
                let cause = row["cause"].as_str();
                same_entry(&failed_entry(target, cause), &row["failed"], &id);
                if !nil_plan {
                    same_entry(
                        &summary_entry(&plan, &text(&row["summary_text"])),
                        &row["summary"],
                        &id,
                    );
                    same_entry(&request_entry(&plan), &row["request"], &id);
                }
            }
            "apply" => {
                let before = entries(&row["before"]);
                let conv_max = row["conv_max"].as_u64().unwrap() as u32;
                let mut conversation = ConversationFile {
                    entries: before.clone(),
                    next_entry_seq: before.len() as i64 + 1,
                    next_turn_seq: 7,
                    token_details_used_tokens: 500,
                    token_details_max_tokens: if conv_max == 64_000 { 0 } else { conv_max },
                    usage_anchor_tokens: 9,
                    usage_anchor_message_count: 4,
                    auto_compaction_pending: true,
                    auto_compaction_prompt_tokens: 5,
                    auto_compaction_reserve_tokens: 6,
                    auto_compaction_triggered_at: "t".into(),
                    auto_compaction_source_model_call_id: "m".into(),
                    ..ConversationFile::default()
                };
                let plan = Plan {
                    trigger: "auto".into(),
                    current_turn_seq: row["plan"]["turn"].as_i64().unwrap(),
                    current_request_id: text(&row["plan"]["req"]),
                    compact_turn_count: 2,
                    messages_to_compact: 5,
                    preserve_current_turn_inputs: row["plan"]["preserve"].as_bool().unwrap(),
                    ..Plan::default()
                };
                apply(&mut conversation, &plan, " the summary ", None);
                let golden = row["after"].as_array().unwrap();
                assert_eq!(conversation.entries.len(), golden.len(), "{id}");
                for (ours, golden) in conversation.entries.iter().zip(golden) {
                    same_entry(ours, golden, &id);
                    assert_eq!(ours.seq, golden["seq"].as_i64().unwrap(), "{id} seq");
                }
                assert_eq!(
                    conversation.next_entry_seq,
                    row["next_entry"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    conversation.next_turn_seq,
                    row["next_turn"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(conversation.token_details_used_tokens, 0, "{id}");
                assert_eq!(conversation.token_details_max_tokens, conv_max, "{id}");
                assert_eq!(conversation.usage_anchor_tokens, 0, "{id}");
                assert_eq!(conversation.usage_anchor_message_count, 0, "{id}");
                assert!(!conversation.auto_compaction_pending, "{id}");
                assert_eq!(conversation.auto_compaction_prompt_tokens, 0, "{id}");
                assert_eq!(conversation.auto_compaction_triggered_at, "", "{id}");
                assert_eq!(conversation.auto_compaction_reserve_tokens, 0, "{id}");
                assert_eq!(
                    conversation.auto_compaction_source_model_call_id, "",
                    "{id}"
                );
            }
            "legacy" => {
                let conversation = ConversationFile {
                    entries: entries(&row["entries"]),
                    token_details_max_tokens: row["max_tokens"].as_u64().unwrap() as u32,
                    ..ConversationFile::default()
                };
                // Nothing here is measured by the local estimate, so what
                // the context holds is what the provider and the pending
                // marker say.
                let tokens = cursor_backend::compaction::pressure_tokens(
                    0,
                    row["used"].as_u64().unwrap() as u32,
                    row["pending"].as_bool().unwrap(),
                    row["prompt"].as_i64().unwrap(),
                );
                let ours = legacy_plan(&LegacyRequest {
                    conversation: &conversation,
                    context_tokens: tokens,
                    message_count: 0,
                    turn_seq: row["stream"]["turn"].as_i64().unwrap(),
                    request_id: &text(&row["stream"]["req"]),
                    latest_user_text: &text(&row["stream"]["user"]),
                    trigger: &text(&row["trigger"]),
                    preserve_current_turn_inputs: row["preserve"].as_bool().unwrap(),
                    manual_instruction: &text(&row["instr"]),
                });
                let golden = &row["plan"];
                if golden.is_null() {
                    assert!(ours.is_none(), "{id}");
                    continue;
                }
                let ours = ours.unwrap_or_else(|| panic!("{id}: no plan"));
                assert_eq!(ours.trigger, text(&golden["trigger"]), "{id}");
                assert_eq!(
                    ours.context_tokens,
                    golden["context_tokens"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.context_window_size,
                    golden["window"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.context_usage_percent,
                    golden["percent"].as_f64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.reserve_tokens,
                    golden["reserve"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.messages_to_compact as i64,
                    golden["to_compact"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.compact_turn_count as i64,
                    golden["turn_count"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(
                    ours.is_first_compaction,
                    golden["first"].as_bool().unwrap(),
                    "{id}"
                );
                assert_eq!(ours.existing_summary, text(&golden["existing"]), "{id}");
                assert_eq!(ours.manual_instruction, text(&golden["manual"]), "{id}");
                assert_eq!(ours.request_source, text(&golden["source"]), "{id}");
                assert_eq!(
                    ours.current_turn_seq,
                    golden["turn"].as_i64().unwrap(),
                    "{id}"
                );
                assert_eq!(ours.current_request_id, text(&golden["req"]), "{id}");
                assert_eq!(ours.current_user_text, text(&golden["user"]), "{id}");
                assert_eq!(
                    ours.preserve_current_turn_inputs,
                    golden["preserve"].as_bool().unwrap(),
                    "{id}"
                );
                let turns = golden["turns"].as_array().unwrap();
                assert_eq!(ours.compacted_turns.len(), turns.len(), "{id}");
                for (ours, golden) in ours.compacted_turns.iter().zip(turns) {
                    assert_eq!(ours.user_text, text(&golden["UserText"]), "{id}");
                    let steps: Vec<String> = golden["Steps"]
                        .as_array()
                        .map(|s| s.iter().map(text).collect())
                        .unwrap_or_default();
                    assert_eq!(ours.steps.len(), steps.len(), "{id}");
                }
            }
            "existing" => {
                let conversation = ConversationFile {
                    entries: entries(&row["entries"]),
                    ..ConversationFile::default()
                };
                assert_eq!(
                    existing_summary_text(&conversation),
                    text(&row["out"]),
                    "{id}"
                );
            }
            "bytes" => {
                let golden = row["out"]
                    .as_str()
                    .map(|encoded| {
                        base64::engine::general_purpose::STANDARD
                            .decode(encoded)
                            .unwrap()
                    })
                    .unwrap_or_default();
                assert_eq!(conversation_summary_bytes(&text(&row["text"])), golden);
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(rows > 1000, "{rows}");
}

#[test]
fn nothing_is_kept_of_the_current_turn_unless_asked() {
    let history = vec![HistoryEntry {
        seq: 1,
        turn_seq: 1,
        request_id: "r".into(),
        kind: "user_message".into(),
        ..HistoryEntry::default()
    }];
    let mut plan = Plan {
        current_turn_seq: 1,
        current_request_id: "r".into(),
        ..Plan::default()
    };
    assert!(preserved_current_turn_entries(&history, &plan).is_empty());
    plan.preserve_current_turn_inputs = true;
    assert_eq!(preserved_current_turn_entries(&history, &plan).len(), 1);
}

#[test]
fn the_rebuilt_prompt_must_fit_the_budget() {
    let plan = Plan {
        context_window_size: 1000,
        reserve_tokens: 100,
        ..Plan::default()
    };
    assert!(validate_candidate_budget(900, &plan).is_ok());
    let overflow = validate_candidate_budget(901, &plan).unwrap_err();
    assert_eq!(overflow.code, "context_overflow_after_compaction");
    assert_eq!(
        overflow.message,
        "compaction result still exceeds context budget after rebuilding the summary (estimated=901 budget=900)"
    );
    let kept = Plan {
        preserve_current_turn_inputs: true,
        ..plan.clone()
    };
    assert_eq!(
        validate_candidate_budget(901, &kept).unwrap_err().message,
        "compaction result still exceeds context budget after preserving the current user input (estimated=901 budget=900)"
    );
    // No budget at all is never enough.
    let none = Plan {
        context_window_size: 100,
        reserve_tokens: 100,
        ..Plan::default()
    };
    assert!(validate_candidate_budget(0, &none).is_err());
}

mod anchored {
    use cursor_backend::compaction::{
        UsageAnchor, anchor_applies, estimate_prompt_tokens, estimate_prompt_tokens_anchored,
    };
    use cursor_backend::model::types::Message;

    fn messages(count: usize) -> Vec<Message> {
        (0..count)
            .map(|_| Message {
                role: "user".into(),
                content: "abcdefghi".into(),
                ..Message::default()
            })
            .collect()
    }

    #[test]
    fn a_message_costs_its_overhead_and_a_third_of_its_text() {
        // 8 overhead + "user" (2) + "abcdefghi" (3).
        assert_eq!(estimate_prompt_tokens(&messages(1), &[]), 13);
        assert_eq!(estimate_prompt_tokens(&messages(2), &["abcdef".into()]), 28);
    }

    #[test]
    fn the_anchor_stands_for_what_it_counted() {
        let anchor = UsageAnchor {
            tokens: 100,
            message_count: 2,
        };
        let tools = ["tool".to_owned()];
        // Nothing after it: exactly what was measured.
        assert_eq!(
            estimate_prompt_tokens_anchored(Some(anchor), &messages(2), &tools),
            100
        );
        // One more message: the measure plus its estimate.
        assert_eq!(
            estimate_prompt_tokens_anchored(Some(anchor), &messages(3), &tools),
            113
        );
        // History got shorter than the anchor: the plain estimate.
        assert_eq!(
            estimate_prompt_tokens_anchored(Some(anchor), &messages(1), &tools),
            estimate_prompt_tokens(&messages(1), &tools)
        );
        // No anchor, a zero count or zero tokens: the plain estimate.
        for none in [
            None,
            Some(UsageAnchor {
                tokens: 0,
                message_count: 1,
            }),
            Some(UsageAnchor {
                tokens: 5,
                message_count: 0,
            }),
        ] {
            assert_eq!(
                estimate_prompt_tokens_anchored(none, &messages(2), &tools),
                estimate_prompt_tokens(&messages(2), &tools)
            );
        }
        assert!(anchor_applies(anchor, 2));
        assert!(!anchor_applies(anchor, 1));
    }
}
