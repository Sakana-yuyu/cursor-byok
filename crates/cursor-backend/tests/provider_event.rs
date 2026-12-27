use std::time::Instant;

use cursor_backend::broker::{Broker, Opening};
use cursor_backend::pass::{Pass, ThinkingDone};
use cursor_backend::provider_event::{ProviderEvent, apply, opaque_thinking_placeholder};
use cursor_backend::turn::Usage;

fn setup() -> (Broker, Pass) {
    let broker = Broker::new();
    broker.open(Opening::new("r")).unwrap();
    (broker, Pass::default())
}

#[tokio::test]
async fn text_and_thinking_are_collected_and_published() {
    let (broker, mut pass) = setup();
    let now = Instant::now();
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::TextDelta("hi".into()),
        now,
    )
    .unwrap();
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::TextDelta(String::new()),
        now,
    )
    .unwrap();
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::ThinkingDelta {
            text: "hm".into(),
            style: 0,
        },
        now,
    )
    .unwrap();
    assert_eq!((pass.text.as_str(), pass.text_deltas), ("hi", 1));
    assert_eq!((pass.reasoning.as_str(), pass.thinking_deltas), ("hm", 1));
    assert_eq!(broker.read("r", 0).unwrap().len(), 3);
}

#[tokio::test]
async fn opaque_reasoning_shows_one_placeholder() {
    let (broker, mut pass) = setup();
    let now = Instant::now();
    let done = || ThinkingDone {
        duration_ms: 5,
        signature: "sig".into(),
        signature_source: "openai_responses".into(),
        opaque: true,
        ..ThinkingDone::default()
    };
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::ThinkingCompleted {
            done: done(),
            style: 0,
        },
        now,
    )
    .unwrap();
    // The placeholder, then the completion.
    assert_eq!(broker.read("r", 0).unwrap().len(), 2);
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::ThinkingCompleted {
            done: done(),
            style: 0,
        },
        now,
    )
    .unwrap();
    // Suppressed the second time: nothing more is said.
    assert_eq!(broker.read("r", 0).unwrap().len(), 2);
    assert_eq!(pass.thinking_suppressed, 1);
    assert_eq!(pass.signature, "sig");
}

#[tokio::test]
async fn readable_reasoning_is_just_completed_and_finish_is_silent() {
    let (broker, mut pass) = setup();
    let now = Instant::now();
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::ThinkingDelta {
            text: "x".into(),
            style: 0,
        },
        now,
    )
    .unwrap();
    let done = ThinkingDone {
        duration_ms: 9,
        signature: "s".into(),
        ..ThinkingDone::default()
    };
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::ThinkingCompleted { done, style: 0 },
        now,
    )
    .unwrap();
    assert_eq!(broker.read("r", 0).unwrap().len(), 2);
    let usage = Usage {
        input_tokens: 3,
        ..Usage::default()
    };
    apply(
        &mut pass,
        &broker,
        "r",
        ProviderEvent::TurnFinished {
            finish_reason: " stop ".into(),
            usage,
        },
        now,
    )
    .unwrap();
    assert_eq!(pass.finish_reason, "stop");
    assert_eq!(pass.usage.input_tokens, 3);
    assert_eq!(broker.read("r", 0).unwrap().len(), 2);
    // A stream that is gone is an error the caller sees.
    assert!(
        apply(
            &mut pass,
            &broker,
            "gone",
            ProviderEvent::TextDelta("a".into()),
            now
        )
        .is_err()
    );
}

#[test]
fn placeholder_text_depends_on_the_source() {
    assert!(opaque_thinking_placeholder(" openai_responses ").contains("OpenAI"));
    assert!(!opaque_thinking_placeholder("anthropic").contains("OpenAI"));
}

#[tokio::test]
async fn tool_call_events() {
    use cursor_backend::provider_event::{partial_tool_call, tool_call_delta};
    use cursor_proto::agent::v1::{ToolCall, ToolCallDelta};
    use std::collections::HashSet;
    let (broker, _) = setup();
    let mut ids = HashSet::new();
    let call = Some(ToolCall::default());
    // No id, or no call: ignored.
    partial_tool_call(&mut ids, &broker, "r", "m", " ", call.clone(), "{").unwrap();
    partial_tool_call(&mut ids, &broker, "r", "m", "c1", None, "{").unwrap();
    assert!(ids.is_empty() && broker.read("r", 0).unwrap().is_empty());
    partial_tool_call(&mut ids, &broker, "r", "m", " c1 ", call, "{\"a\"").unwrap();
    assert!(ids.contains("c1"));
    assert_eq!(broker.read("r", 0).unwrap().len(), 1);
    tool_call_delta(&broker, "r", "m", "c1", None).unwrap();
    tool_call_delta(&broker, "r", "m", " ", Some(ToolCallDelta::default())).unwrap();
    assert_eq!(broker.read("r", 0).unwrap().len(), 1);
    tool_call_delta(&broker, "r", "m", "c1", Some(ToolCallDelta::default())).unwrap();
    assert_eq!(broker.read("r", 0).unwrap().len(), 2);
}

#[tokio::test]
async fn provider_error_ends_the_turn() {
    use cursor_backend::provider_event::ApplyError;
    let (broker, mut pass) = setup();
    let now = Instant::now();
    assert_eq!(
        apply(
            &mut pass,
            &broker,
            "r",
            ProviderEvent::ProviderError(Some("rate limited".into())),
            now
        ),
        Err(ApplyError::ProviderTerminal("rate limited".into()))
    );
    assert_eq!(
        apply(
            &mut pass,
            &broker,
            "r",
            ProviderEvent::ProviderError(None),
            now
        ),
        Err(ApplyError::ProviderTerminal("provider error".into()))
    );
    assert!(broker.read("r", 0).unwrap().is_empty());
}

#[test]
fn tool_context_takes_text_and_keeps_reasoning() {
    use cursor_backend::provider_event::take_tool_context;
    let mut pass = Pass::default();
    pass.text_delta("before ");
    pass.thinking_delta("because");
    pass.signature = "sig".into();
    pass.summary = vec![1, 2];
    let ctx = take_tool_context(&mut pass);
    assert_eq!(ctx.flush_text.as_deref(), Some("before "));
    assert_eq!(
        (ctx.reasoning.as_str(), ctx.signature.as_str()),
        ("because", "sig")
    );
    assert_eq!(ctx.summary, vec![1, 2]);
    assert!(pass.text.is_empty());
    assert_eq!(pass.reasoning, "because");
    // Blank text is not written; it is dropped all the same.
    pass.text_delta("  \n");
    let ctx = take_tool_context(&mut pass);
    assert_eq!(ctx.flush_text, None);
    assert!(pass.text.is_empty());
}
