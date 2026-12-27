//! The output budget of a provider request, against Go's
//! `resolveProviderOutputBudget` (with no prompt to measure).

use cursor_backend::compaction::window_size;
use cursor_backend::output_budget::{DEFAULT_MAX_OUTPUT_TOKENS, Input, resolve, validate_request};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn input<'a>(model_id: &'a str, window: i64, prompt: i64) -> Input<'a> {
    Input {
        model_id,
        model_name: "",
        configured_max_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
        configured_from_channel: false,
        context_window: window,
        estimated_prompt_tokens: prompt,
        thinking_effort: "",
        recovery_floor: 0,
    }
}

#[test]
fn output_budget_matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/output_budget.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let window = window_size(row["window"].as_u64().unwrap() as u32);
        let budget = resolve(&Input {
            model_id: text(&row["id"]),
            model_name: text(&row["name"]),
            configured_max_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            configured_from_channel: false,
            context_window: window,
            estimated_prompt_tokens: 0,
            thinking_effort: text(&row["effort"]),
            recovery_floor: row["floor"].as_i64().unwrap(),
        });
        let context = format!("{row}");
        assert_eq!(budget.max_tokens, row["max"].as_i64().unwrap(), "{context}");
        assert_eq!(
            budget.thinking_enabled,
            row["thinking"].as_bool().unwrap(),
            "{context}"
        );
        assert_eq!(
            budget.catalog_model_key,
            text(&row["catalog_key"]),
            "{context}"
        );
        assert_eq!(
            budget.catalog_max_output_tokens,
            row["catalog_max"].as_i64().unwrap(),
            "{context}"
        );
        assert_eq!(
            budget.catalog_supports_thinking,
            row["catalog_thinking"].as_bool().unwrap(),
            "{context}"
        );
        assert_eq!(window, row["window_knob"].as_i64().unwrap(), "{context}");
    }
    assert!(rows > 3_000, "{rows}");
}

#[test]
fn the_answer_never_crowds_out_the_prompt() {
    // 10_000 window, 9_000 prompt: 1_000 left, less the 1_024 margin.
    let budget = resolve(&input("x", 10_000, 9_000));
    assert_eq!(budget.max_tokens, 1);
    assert_eq!(budget.remaining_tokens, 1_000);
    // Room for more than asked leaves the ask alone.
    assert_eq!(resolve(&input("x", 100_000, 1_000)).max_tokens, 4096);
    // Just enough room for less than asked cuts it.
    assert_eq!(resolve(&input("x", 10_000, 5_000)).max_tokens, 3_976);
    // An unknown prompt or window is never a reason to cut.
    assert_eq!(resolve(&input("x", 10_000, 0)).max_tokens, 4096);
    assert_eq!(resolve(&input("x", 0, 5_000)).max_tokens, 4096);
}

#[test]
fn a_channel_setting_and_a_recovery_floor_are_used() {
    let mut set = input("x", 0, 0);
    set.configured_max_tokens = 9_000;
    set.configured_from_channel = true;
    assert_eq!(resolve(&set).max_tokens, 9_000);
    set.configured_max_tokens = 0;
    assert_eq!(resolve(&set).max_tokens, 4096);
    set.recovery_floor = 12_000;
    assert_eq!(resolve(&set).max_tokens, 12_000);
    set.recovery_floor = 100;
    assert_eq!(resolve(&set).max_tokens, 4096);
}

#[test]
fn a_request_that_cannot_fit_is_refused() {
    assert_eq!(validate_request(10_000, 5_000, 3_976), Ok(()));
    assert_eq!(
        validate_request(10_000, 5_000, 3_977).unwrap_err(),
        "provider request exceeds context window after compaction (input=5000 output=3977 safety=1024 window=10000)"
    );
    assert_eq!(
        validate_request(10_000, 9_999, 0).unwrap_err(),
        "provider request exceeds context window after compaction (input=9999 output=1 safety=1024 window=10000)"
    );
    assert_eq!(validate_request(0, 99_999, 5), Ok(()));
    assert_eq!(validate_request(100, 0, 5), Ok(()));
}
