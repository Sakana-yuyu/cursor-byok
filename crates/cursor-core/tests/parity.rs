//! Behaviour added to the Go packages after the golden cases were recorded.

use cursor_core::{historymetrics::*, i18n, modelcontext::*, runtime::*};
use serde_json::json;

#[test]
fn cleared_spending_leaves_the_totals() {
    let event = |cleared| json!({"kind": "provider_call", "provider": "openai", "spend_cleared": cleared, "inputTokens": 1});
    let spends = summarize_provider_spend(Some(vec![event(true), event(false)])).unwrap();
    assert_eq!(spends[0]["providerCalls"], 1);
}

#[test]
fn spend_scope_requires_an_explicit_target_and_a_sane_range() {
    let mut scope = ProviderSpendScope::default();
    assert!(scope.validate().is_err());
    scope.all_stations = true;
    assert!(scope.validate().is_ok());
    (scope.start_unix_ms, scope.end_unix_ms) = (10, 10);
    assert!(scope.validate().is_err());
    scope = ProviderSpendScope {
        station: "relay.example".into(),
        start_unix_ms: 10,
        end_unix_ms: 20,
        ..ProviderSpendScope::default()
    };
    assert!(scope.matches(10, "", "https://relay.example/v1", "openai"));
    assert!(!scope.matches(20, "", "https://relay.example/v1", "openai"));
    assert!(!scope.matches(15, "other", "", ""));
}

#[test]
fn legacy_grok_turns_are_reconstructed_once() {
    let turn = "11111111-1111-1111-1111-111111111111";
    let call = |index: u8, status: &str, at: &str| {
        json!({"kind": "provider_call", "role": "parent", "status": status, "at": at,
               "output_tokens": 5,
               "event_id": format!("{turn}::22222222-2222-2222-2222-222222222222-{index}-ab12")})
    };
    let events = vec![
        call(0, "error", "2026-01-01T00:00:00Z"),
        call(1, "completed", "2026-01-01T00:00:01.5Z"),
    ];
    let turns = legacy_grok_turns(&events);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["eventId"], format!("turn::{turn}"));
    assert_eq!(turns[0]["at"], "2026-01-01T00:00:01.5Z");

    // Without the first call, or with an explicit end event, nothing is invented.
    assert!(legacy_grok_turns(&events[1..]).is_empty());
    let mut ended = events.clone();
    ended.push(json!({"kind": "turn_finalized", "event_id": format!("turn::{turn}")}));
    assert!(legacy_grok_turns(&ended).is_empty());
}

#[test]
fn picker_texts_exist_in_every_locale() {
    for locale in ["zh-CN", "en-US", "ja-JP", "ru-RU"] {
        for key in [
            "local", "chat", "default", "reset", "invalid", "failed", "native",
        ] {
            let key = format!("picker.{key}");
            let text = i18n::t(locale.into(), key.clone()).unwrap();
            assert!(!text.is_empty() && text != key, "{locale} {key}");
        }
    }
}

#[test]
fn effort_menus_follow_channel_and_policy_limits() {
    assert_eq!(normalize_standard_thinking_effort(" Extra-High "), "xhigh");
    assert_eq!(cap_thinking_effort("max", "medium"), "medium");
    assert_eq!(cap_thinking_effort("turbo", "low"), "turbo");

    let adapter = AdapterEffort {
        adapter_type: "openai".into(),
        reasoning_effort: "high".into(),
        custom_thinking_efforts: vec!["turbo".into()],
        ..AdapterEffort::default()
    };
    assert_eq!(
        adapter.thinking_effort_values(),
        ["disabled", "low", "medium", "high", "xhigh", "turbo", "max"]
    );
    let limited = adapter.for_grok_picker("medium");
    assert_eq!(limited.default_thinking_effort(), "medium");
    assert_eq!(
        limited.thinking_effort_values(),
        ["disabled", "low", "medium", "turbo"]
    );
}

#[test]
fn grok_menu_keeps_a_disabled_choice_and_drops_an_unsupported_effort() {
    let menu = GrokBuildMenu {
        enabled: true,
        models: vec![GrokBuildModel {
            id: "a".into(),
            efforts: vec!["low".into()],
            ..GrokBuildModel::default()
        }],
        override_id: "gone".into(),
        override_effort: "low".into(),
        ..GrokBuildMenu::default()
    };
    assert_eq!(menu.current_id(), "gone");
    assert_eq!(menu.current_choice().effort, "");
    assert!(menu.accepts(&GrokBuildChoice::default()));
}
