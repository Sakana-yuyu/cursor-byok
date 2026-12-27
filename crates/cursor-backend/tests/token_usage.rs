//! Checks the usage figures, record ids and auto-compaction state against Go.

use cursor_backend::history::{ConversationFile, Timestamp};
use cursor_backend::token_usage::*;
use cursor_backend::usage_store::UsageStore;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_owned()
}
fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap()
}

fn usage(v: &Value) -> TurnUsage {
    TurnUsage {
        provider: s(v, "Provider"),
        model: s(v, "Model"),
        role: s(v, "Role"),
        parent_model: s(v, "ParentModel"),
        logical_model: s(v, "LogicalModel"),
        provider_model: s(v, "ProviderModel"),
        model_group_id: s(v, "ModelGroupID"),
        task_id: s(v, "TaskID"),
        execution_mode: s(v, "ExecutionMode"),
        supervisor_model: s(v, "SupervisorModel"),
        reviewer_model: s(v, "ReviewerModel"),
        base_url: s(v, "BaseURL"),
        group_name: s(v, "GroupName"),
        error_code: s(v, "ErrorCode"),
        degraded: s(v, "Degraded"),
        input_tokens: n(v, "InputTokens"),
        output_tokens: n(v, "OutputTokens"),
        cache_read_tokens: n(v, "CacheReadTokens"),
        cache_write_tokens: n(v, "CacheWriteTokens"),
        usage_present: v["UsagePresent"].as_bool().unwrap(),
        cache_read_present: v["CacheReadPresent"].as_bool().unwrap(),
        cache_write_present: v["CacheWritePresent"].as_bool().unwrap(),
    }
}

#[test]
fn figures_and_ids_match_go() {
    let mut count = 0;
    for (i, line) in include_str!("golden/token_usage.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {i}");
        let u = usage(&row["usage"]);
        assert_eq!(u.has_any(), row["has_any"].as_bool().unwrap(), "{at}");
        assert_eq!(
            u.cache_usage_complete(),
            row["cache_complete"].as_bool().unwrap(),
            "{at}"
        );
        assert_eq!(u.prompt_tokens_total(), n(&row, "prompt"), "{at}");
        assert_eq!(u.request_tokens_total(), n(&row, "request_total"), "{at}");
        assert_eq!(
            normalize_turn_status(&s(&row, "status")),
            s(&row, "turn_status"),
            "{at}"
        );
        assert_eq!(
            normalize_provider_status(&s(&row, "status"), u.usage_present),
            s(&row, "provider_status"),
            "{at}"
        );
        assert_eq!(
            extract_error_code(&s(&row, "text")),
            s(&row, "error_code"),
            "{at}"
        );
        assert_eq!(
            parse_error_status(&s(&row, "text")),
            n(&row, "parse"),
            "{at}"
        );
        assert_eq!(
            turn_event_id(&s(&row, "conv"), n(&row, "seq2"), &s(&row, "request")),
            s(&row, "turn_id"),
            "{at}"
        );
        assert_eq!(
            event_id(&s(&row, "request"), &s(&row, "call")),
            s(&row, "event_id"),
            "{at}"
        );
        let values: Vec<i64> = row["max_in"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(max_positive(&values), n(&row, "max"), "{at}");
        assert_eq!(
            i64::from(clamp_to_u32(n(&row, "clamp_in"))),
            n(&row, "clamp"),
            "{at}"
        );
        let cause = &row["cause_text"];
        let terminal = row.get("cause_term").and_then(Value::as_str);
        assert_eq!(
            extract_error_code_from_cause(
                row["cause_http"].as_i64(),
                cause.as_str().unwrap(),
                terminal
            ),
            s(&row, "cause_code"),
            "{at}"
        );
        let state_in = &row["state_in"];
        let mut conversation = ConversationFile {
            token_details_max_tokens: n(state_in, "max") as u32,
            auto_compaction_pending: true,
            auto_compaction_prompt_tokens: 5,
            auto_compaction_source_model_call_id: "old".into(),
            ..ConversationFile::default()
        };
        let triggered = time::OffsetDateTime::parse(&s(state_in, "at"), &Rfc3339).unwrap();
        update_auto_compaction_state(
            &mut conversation,
            n(state_in, "prompt"),
            n(state_in, "reserve"),
            &s(state_in, "call"),
            Timestamp(triggered),
        );
        let want = &row["state"];
        assert_eq!(
            conversation.auto_compaction_pending,
            want["pending"].as_bool().unwrap(),
            "{at}"
        );
        assert_eq!(
            conversation.auto_compaction_prompt_tokens,
            n(want, "prompt"),
            "{at}"
        );
        assert_eq!(
            conversation.auto_compaction_reserve_tokens,
            n(want, "reserve"),
            "{at}"
        );
        assert_eq!(
            conversation.auto_compaction_triggered_at,
            s(want, "at"),
            "{at}"
        );
        assert_eq!(
            conversation.auto_compaction_source_model_call_id,
            s(want, "call"),
            "{at}"
        );
        let event = standalone_event(
            &s(&row, "request"),
            &s(&row, "call"),
            &s(&row, "status"),
            &u,
            &s(&row, "text"),
            Timestamp::now(),
        );
        let root = std::env::temp_dir().join(format!("token-usage-{}-{i}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let got = event.map(|event| {
            let store = UsageStore::new(root.to_str().unwrap());
            store.upsert_event(event).unwrap();
            store.flush().unwrap();
            let doc: Value =
                serde_json::from_slice(&std::fs::read(root.join("usage.json")).unwrap()).unwrap();
            let mut first = doc["recent_events"][0].clone();
            first.as_object_mut().unwrap().remove("at");
            first
        });
        let _ = std::fs::remove_dir_all(&root);
        match (&row["event"], got) {
            (Value::Null, None) => {}
            (want, Some(got)) => assert_eq!(&got, want, "{at}"),
            (want, got) => panic!("{at}: {want} vs {got:?}"),
        }
        count += 1;
    }
    assert_eq!(count, 700);
}

fn update<'a>(usage: &'a TurnUsage, anchor: i64, finalize: bool) -> TokenStateUpdate<'a> {
    TokenStateUpdate {
        usage,
        anchor_count: anchor,
        context_window_tokens: 100_000,
        finalize_auto_compaction: finalize,
        reserve_tokens: 10_000,
        model_call_id: " call ",
        now: Timestamp::now(),
    }
}

#[test]
fn a_call_sets_usage_anchor_and_window() {
    let usage = TurnUsage {
        input_tokens: 60_000,
        cache_read_tokens: 25_000,
        output_tokens: 7_000,
        ..TurnUsage::default()
    };
    let mut conversation = ConversationFile::default();
    apply_token_state(&mut conversation, &update(&usage, 12, false));
    assert_eq!(conversation.token_details_used_tokens, 85_000);
    assert_eq!(conversation.usage_anchor_tokens, 85_000);
    assert_eq!(conversation.usage_anchor_message_count, 12);
    assert_eq!(conversation.token_details_max_tokens, 100_000);
    assert!(!conversation.auto_compaction_pending);

    // A side request leaves the anchor alone; an existing window stays.
    conversation.token_details_max_tokens = 90_000;
    apply_token_state(&mut conversation, &update(&usage, 0, true));
    assert_eq!(conversation.usage_anchor_message_count, 12);
    assert_eq!(conversation.token_details_max_tokens, 90_000);
    // 85k prompt + 7k output leaves 0 of 90k: compaction is due.
    assert!(conversation.auto_compaction_pending);
    assert_eq!(conversation.auto_compaction_prompt_tokens, 92_000);
    assert_eq!(conversation.auto_compaction_source_model_call_id, "call");

    clear_usage_anchor(&mut conversation);
    assert_eq!(conversation.usage_anchor_tokens, 0);
    assert_eq!(conversation.usage_anchor_message_count, 0);
}

#[test]
fn a_call_without_input_keeps_the_old_figures() {
    let usage = TurnUsage {
        output_tokens: 5,
        ..TurnUsage::default()
    };
    let mut conversation = ConversationFile {
        token_details_used_tokens: 7,
        usage_anchor_tokens: 9,
        usage_anchor_message_count: 3,
        ..ConversationFile::default()
    };
    apply_token_state(&mut conversation, &update(&usage, 4, false));
    assert_eq!(conversation.token_details_used_tokens, 7);
    assert_eq!(conversation.usage_anchor_tokens, 9);
    assert_eq!(conversation.usage_anchor_message_count, 3);
}

#[test]
fn small_cases() {
    assert!(!TurnUsage::default().has_any());
    assert!(
        TurnUsage {
            cache_write_tokens: 1,
            ..TurnUsage::default()
        }
        .has_any()
    );
    assert_eq!(max_positive(&[-5, -2]), 0);
    assert_eq!(parse_error_status("x status=7"), 7);
    assert_eq!(parse_error_status("status=1 then status=22"), 1);
    assert_eq!(parse_error_status("status="), 0);
}
