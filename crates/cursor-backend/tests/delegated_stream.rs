//! What a delegated worker takes from a model call's events.

use cursor_backend::delegated_stream::{Accumulator, Effect, visible_progress};
use cursor_backend::model::types::{ModelEvent, ReasoningItem, Usage};
use serde_json::json;

fn tool_call(id: &str) -> ModelEvent {
    ModelEvent::ToolCall {
        call_id: id.into(),
        provider_call_id: format!("p-{id}"),
        name: "Read".into(),
        arguments: "{}".into(),
        item_id: format!("i-{id}"),
        item_status: "completed".into(),
    }
}

fn signed(signature: &str, item: Option<ReasoningItem>) -> ModelEvent {
    ModelEvent::ThinkingCompleted {
        duration_ms: 5,
        signature: signature.into(),
        opaque: false,
        item,
    }
}

fn identity(text: &str) -> String {
    text.to_string()
}

#[test]
fn text_is_gathered_and_shown_in_pieces() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    let effects = acc.push(&ModelEvent::TextDelta("hello ".into()));
    assert_eq!(
        effects,
        vec![Effect::Progress, Effect::TextDelta("hello ".into())]
    );
    // Enough text gathers into one update.
    let long = "x".repeat(320);
    let effects = acc.push(&ModelEvent::TextDelta(long.clone()));
    assert_eq!(
        effects,
        vec![
            Effect::Progress,
            Effect::TextDelta(long.clone()),
            Effect::VisibleUpdate(format!("hello {long}")),
        ]
    );
    // What is left when the turn ends is shown too, even if short.
    acc.push(&ModelEvent::TextDelta(" tail ".into()));
    let effects = acc.push(&ModelEvent::TurnFinished {
        finish_reason: "stop".into(),
        usage: Usage::default(),
    });
    assert_eq!(effects, vec![Effect::VisibleUpdate("tail".into())]);
    let outcome = acc.finish();
    assert_eq!(outcome.text, format!("hello {long} tail "));
    assert!(outcome.usage.is_some());
}

#[test]
fn update_at_exactly_the_minimum_is_shown() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    let effects = acc.push(&ModelEvent::TextDelta("y".repeat(319)));
    assert_eq!(effects.len(), 2);
    let effects = acc.push(&ModelEvent::TextDelta("y".into()));
    assert_eq!(effects.len(), 3);
}

#[test]
fn an_update_that_cleans_to_nothing_is_not_shown() {
    let sanitize = |_: &str| String::new();
    let mut acc = Accumulator::new(&sanitize);
    let effects = acc.push(&ModelEvent::TextDelta("z".repeat(400)));
    assert_eq!(effects.len(), 2);
    let effects = acc.push(&ModelEvent::TurnFinished {
        finish_reason: "stop".into(),
        usage: Usage::default(),
    });
    assert!(effects.is_empty());
}

#[test]
fn a_shown_update_is_cut_to_its_length() {
    let sanitize = |text: &str| format!("<{text}>");
    let shown = visible_progress("  hello  ", &sanitize);
    assert_eq!(shown, "<hello>");
    let text = "a".repeat(2000);
    let shown = visible_progress(&text, &identity);
    assert_eq!(shown.len(), 1203);
    assert!(shown.ends_with("aaa..."));
    assert_eq!(visible_progress("   ", &identity), "");
    // Exactly the limit is kept whole.
    let exact = "a".repeat(1200);
    assert_eq!(visible_progress(&exact, &identity), exact);
    assert_eq!(
        visible_progress(&format!("{exact}b"), &identity),
        format!("{exact}...")
    );
    // Blanks left at the cut are dropped before the dots.
    let spaced = format!("{}{}tail", "a".repeat(1190), " ".repeat(20));
    assert_eq!(
        visible_progress(&spaced, &identity),
        format!("{}...", "a".repeat(1190))
    );
    // Cut inside a character: the stray bytes read as replacement marks.
    let text = "é".repeat(700);
    let shown = visible_progress(&text, &identity);
    assert!(shown.ends_with("é..."));
    assert_eq!(shown.chars().filter(|c| *c == 'é').count(), 600);
}

#[test]
fn a_tool_call_carries_the_thinking_that_led_to_it() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    acc.push(&ModelEvent::ThinkingDelta("think ".into()));
    acc.push(&ModelEvent::ThinkingDelta("hard".into()));
    acc.push(&signed(" sig ", None));
    acc.push(&tool_call("a"));
    // The next call starts without it.
    acc.push(&ModelEvent::ThinkingDelta("again".into()));
    acc.push(&tool_call("b"));
    let outcome = acc.finish();
    let [a, b] = &outcome.invocations[..] else {
        panic!()
    };
    assert_eq!(a.reasoning_content, "think hard");
    assert_eq!(a.reasoning_signature, "sig");
    assert_eq!(a.reasoning_signature_source, "anthropic");
    assert_eq!(a.reasoning_provider_item_id, "");
    assert_eq!(a.call_id, "a");
    assert_eq!(a.provider_call_id, "p-a");
    assert_eq!(a.provider_item_id, "i-a");
    assert_eq!(a.provider_status, "completed");
    assert_eq!(b.reasoning_content, "again");
    assert_eq!(b.reasoning_signature, "");
    assert_eq!(b.reasoning_signature_source, "");
}

#[test]
fn a_responses_item_travels_with_its_signature() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    acc.push(&signed(
        "enc",
        Some(ReasoningItem {
            id: " rs_1 ".into(),
            status: " completed ".into(),
            summary: json!([{"text": "s"}]),
        }),
    ));
    acc.push(&tool_call("a"));
    let outcome = acc.finish();
    let call = &outcome.invocations[0];
    assert_eq!(call.reasoning_signature_source, "openai_responses");
    assert_eq!(call.reasoning_provider_item_id, "rs_1");
    assert_eq!(call.reasoning_provider_status, "completed");
    assert_eq!(call.reasoning_provider_summary, json!([{"text": "s"}]));
}

#[test]
fn an_unsigned_thinking_leaves_what_was_signed_before() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    acc.push(&signed("first", None));
    acc.push(&signed("   ", None));
    acc.push(&tool_call("a"));
    assert_eq!(acc.finish().invocations[0].reasoning_signature, "first");
}

#[test]
fn the_end_of_a_turn_drops_thinking_no_call_used() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    acc.push(&ModelEvent::ThinkingDelta("unused".into()));
    acc.push(&signed("s", None));
    acc.push(&ModelEvent::TurnFinished {
        finish_reason: "stop".into(),
        usage: Usage {
            input_tokens: 7,
            present: true,
            ..Usage::default()
        },
    });
    acc.push(&tool_call("late"));
    let outcome = acc.finish();
    assert_eq!(outcome.invocations[0].reasoning_content, "");
    assert_eq!(outcome.invocations[0].reasoning_signature, "");
    assert_eq!(outcome.usage.unwrap().input_tokens, 7);
}

#[test]
fn each_kind_of_event_asks_for_what_it_should() {
    let sanitize = identity;
    let mut acc = Accumulator::new(&sanitize);
    assert_eq!(
        acc.push(&ModelEvent::ThinkingDelta("t".into())),
        vec![Effect::Progress, Effect::ThinkingDelta("t".into())]
    );
    assert!(acc.push(&signed("s", None)).is_empty());
    assert_eq!(acc.push(&tool_call("a")), vec![Effect::Progress]);
}
