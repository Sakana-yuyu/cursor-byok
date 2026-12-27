//! A pass's collected text and reasoning against what Go did with the same
//! events, and the rules for starting and ending a pass.

use std::time::{Duration, Instant};

use cursor_backend::pass::{
    PASS_LIMIT, Pass, PassLimit, TURN_DURATION_LIMIT, ThinkingDone, ThinkingOutcome,
};
use cursor_backend::turn::Usage;
use serde_json::{Value, json};

#[test]
fn collecting_text_and_reasoning_matches_go() {
    let golden = include_str!("golden/pass.jsonl");
    let now = Instant::now();
    let mut steps = 0;
    for line in golden.lines() {
        let scenario: Value = serde_json::from_str(line).unwrap();
        let mut pass = Pass::default();
        let mut published = 0;
        for (event, want) in scenario["events"]
            .as_array()
            .unwrap()
            .iter()
            .zip(scenario["states"].as_array().unwrap())
        {
            let str_of = |key: &str| event[key].as_str().unwrap().to_owned();
            match event["kind"].as_str().unwrap() {
                "text" => {
                    pass.text_delta(&str_of("text"));
                    published += 1;
                }
                "thinking" => {
                    pass.thinking_delta(&str_of("text"));
                    published += 1;
                }
                "completed" => {
                    let outcome = pass.thinking_completed(
                        &ThinkingDone {
                            duration_ms: i32::try_from(event["duration"].as_i64().unwrap())
                                .unwrap(),
                            signature: str_of("signature"),
                            signature_source: str_of("source"),
                            opaque: event["opaque"].as_bool().unwrap(),
                            item_id: str_of("item"),
                            status: str_of("status"),
                            summary: str_of("summary").into_bytes(),
                        },
                        now,
                    );
                    published +=
                        usize::from(outcome.placeholder) + usize::from(!outcome.suppressed);
                }
                "finished" => pass.finished(
                    &str_of("reason"),
                    Usage {
                        input_tokens: event["in"].as_i64().unwrap(),
                        output_tokens: event["out"].as_i64().unwrap(),
                        cache_read_tokens: event["cr"].as_i64().unwrap(),
                        cache_write_tokens: event["cw"].as_i64().unwrap(),
                        usage_present: event["p"].as_bool().unwrap(),
                        cache_read_present: event["crp"].as_bool().unwrap(),
                        cache_write_present: event["cwp"].as_bool().unwrap(),
                    },
                ),
                other => panic!("{other}"),
            }
            let got = json!({
                "text": pass.text, "textDeltas": pass.text_deltas,
                "reasoning": pass.reasoning, "signature": pass.signature,
                "source": pass.signature_source, "item": pass.item_id,
                "status": pass.status,
                "summary": String::from_utf8(pass.summary.clone()).unwrap(),
                "thinkingDeltas": pass.thinking_deltas, "completed": pass.thinking_completed,
                "suppressed": pass.thinking_suppressed, "published": pass.synthetic_published,
                "started": pass.synthetic_started.is_some(), "finish": pass.finish_reason,
                "events": published,
                "usage": [pass.usage.input_tokens, pass.usage.output_tokens,
                    pass.usage.cache_read_tokens, pass.usage.cache_write_tokens,
                    pass.usage.usage_present, pass.usage.cache_read_present,
                    pass.usage.cache_write_present],
            });
            assert_eq!(&got, want, "{line}");
            steps += 1;
        }
    }
    assert_eq!(steps, 150 * 14);
}

fn opaque(duration_ms: i32) -> ThinkingDone {
    ThinkingDone {
        duration_ms,
        opaque: true,
        ..ThinkingDone::default()
    }
}

#[test]
fn reasoning_that_cannot_be_read_is_shown_once_with_how_long_it_took() {
    let start = Instant::now();
    let mut pass = Pass::default();
    pass.begin_turn(start);
    pass.begin_pass(start).unwrap();
    let later = start + Duration::from_millis(1500);
    let first = pass.thinking_completed(&opaque(0), later);
    assert_eq!(
        first,
        ThinkingOutcome {
            placeholder: true,
            suppressed: false,
            duration_ms: 1500,
            completed: 1
        }
    );
    // A duration the provider gave is kept; later ends are not reported.
    let second = pass.thinking_completed(&opaque(40), later);
    assert!(second.suppressed && !second.placeholder);
    assert_eq!((second.duration_ms, second.completed), (40, 2));
    assert_eq!(pass.thinking_suppressed, 1);
    // The placeholder belongs to the turn: another pass does not show it again.
    pass.begin_pass(later).unwrap();
    assert!(pass.synthetic_published);
    assert_eq!(pass.thinking_suppressed, 0);
    assert!(pass.thinking_completed(&opaque(0), later).suppressed);
    // A new turn does.
    pass.begin_turn(later);
    assert!(pass.thinking_completed(&opaque(0), later).placeholder);
}

#[test]
fn a_duration_is_at_least_a_millisecond() {
    let now = Instant::now();
    let mut pass = Pass::default();
    pass.begin_pass(now).unwrap();
    assert_eq!(pass.thinking_completed(&opaque(-5), now).duration_ms, 1);
}

#[test]
fn text_that_was_read_is_not_replaced_by_a_placeholder() {
    let now = Instant::now();
    let mut pass = Pass::default();
    pass.thinking_delta("  \n");
    assert!(pass.thinking_completed(&opaque(0), now).placeholder);
    let mut pass = Pass::default();
    pass.thinking_delta("thought");
    assert!(!pass.thinking_completed(&opaque(0), now).placeholder);
    // A signature alone only counts for the Responses protocol.
    let mut pass = Pass::default();
    let signed = ThinkingDone {
        signature: "s".into(),
        signature_source: " other ".into(),
        ..ThinkingDone::default()
    };
    let outcome = pass.thinking_completed(&signed, now);
    assert!(!outcome.placeholder && !outcome.suppressed);
    assert_eq!(pass.signature_source, "other");
    let signed = ThinkingDone {
        signature_source: "openai_responses".into(),
        ..signed
    };
    assert!(pass.thinking_completed(&signed, now).placeholder);
}

#[test]
fn a_pass_starts_clean_and_a_turn_runs_out_of_passes_or_time() {
    let start = Instant::now();
    let mut pass = Pass::default();
    pass.begin_turn(start);
    pass.text_delta("a");
    pass.thinking_delta("b");
    pass.finished("stop", Usage::default());
    pass.tool_invoked();
    pass.terminal_tool_invocation = true;
    assert!(pass.has_output());
    assert_eq!(pass.begin_pass(start), Ok(1));
    assert!(!pass.has_output());
    assert_eq!(
        (pass.finish_reason.as_str(), pass.tool_invocations),
        ("", 0)
    );
    // The end of a pass leaves how often, and the turn's own marks.
    pass.text_delta("x");
    pass.tool_invoked();
    pass.end_pass();
    assert_eq!((pass.text_deltas, pass.tool_invocations), (1, 0));
    assert!(pass.text.is_empty() && !pass.terminal_tool_invocation);
    assert!(pass.has_output(), "the text came, though it was handed on");

    let mut pass = Pass {
        pass_count: PASS_LIMIT - 1,
        ..Pass::default()
    };
    assert_eq!(pass.begin_pass(start), Ok(PASS_LIMIT));
    assert_eq!(pass.begin_pass(start), Err(PassLimit::Passes));
    assert_eq!(
        PassLimit::Passes.to_string(),
        "达到单回合 provider 调用上限 200，疑似死循环，已安全停止"
    );

    let mut pass = Pass::default();
    pass.begin_turn(start);
    let almost = start + TURN_DURATION_LIMIT - Duration::from_millis(1);
    assert!(pass.begin_pass(almost).is_ok());
    assert_eq!(
        pass.begin_pass(start + TURN_DURATION_LIMIT),
        Err(PassLimit::Duration)
    );
    assert_eq!(
        PassLimit::Duration.to_string(),
        "达到单回合时长上限 3h0m0s，已安全停止"
    );
    // A pass limit wins when both are over.
    let mut both = Pass {
        pass_count: PASS_LIMIT,
        turn_started: Some(start),
        ..Pass::default()
    };
    assert_eq!(
        both.begin_pass(start + TURN_DURATION_LIMIT),
        Err(PassLimit::Passes)
    );
}

#[test]
fn a_new_turn_forgets_what_the_last_one_kept() {
    let now = Instant::now();
    let mut pass = Pass::default();
    pass.begin_pass(now).unwrap();
    pass.thinking_completed(&opaque(1), now);
    pass.tool_quarantine.push("t".into());
    pass.pass_tool_names.push("u".into());
    pass.begin_turn(now);
    assert!(pass.synthetic_started.is_none() && !pass.synthetic_published);
    assert!(pass.tool_quarantine.is_empty() && pass.pass_tool_names.is_empty());
    assert_eq!(pass.turn_started, Some(now));
    assert_eq!(pass.pass_count, 1, "the stream's passes are counted on");
    assert_eq!(pass.thinking_completed, 0);
}

#[test]
fn a_pass_starts_without_what_the_last_one_signed_or_counted() {
    let now = Instant::now();
    let mut pass = Pass::default();
    let signed = ThinkingDone {
        signature: " sig ".into(),
        signature_source: " src ".into(),
        item_id: " item ".into(),
        status: " done ".into(),
        summary: b"[1]".to_vec(),
        ..ThinkingDone::default()
    };
    pass.thinking_completed(&signed, now);
    pass.finished(
        " stop ",
        Usage {
            input_tokens: 3,
            ..Usage::default()
        },
    );
    assert_eq!(
        (
            pass.signature.as_str(),
            pass.signature_source.as_str(),
            pass.item_id.as_str(),
            pass.status.as_str(),
            pass.summary.as_slice(),
            pass.finish_reason.as_str(),
        ),
        ("sig", "src", "item", "done", &b"[1]"[..], "stop")
    );
    for restart in [
        Pass::begin_pass as fn(&mut Pass, Instant) -> Result<u32, PassLimit>,
        |pass, now| {
            pass.begin_turn(now);
            Ok(0)
        },
    ] {
        let mut pass = pass.clone();
        restart(&mut pass, now).unwrap();
        assert!(pass.signature.is_empty() && pass.signature_source.is_empty());
        assert!(pass.item_id.is_empty() && pass.status.is_empty());
        assert!(pass.summary.is_empty() && pass.finish_reason.is_empty());
        assert_eq!(pass.usage, Usage::default());
        assert_eq!(pass.thinking_completed, 0);
    }
    let mut ended = pass.clone();
    ended.end_pass();
    assert!(ended.signature.is_empty() && ended.summary.is_empty());
    assert_eq!(ended.usage, Usage::default());
    assert_eq!(ended.thinking_completed, 1, "how often is kept");
}

#[test]
fn reasoning_is_counted_by_the_piece_and_measured_in_bytes() {
    let mut pass = Pass::default();
    assert_eq!(pass.thinking_delta("é"), (1, 2));
    assert_eq!(pass.thinking_delta(""), (2, 2));
    assert_eq!(pass.text_delta(""), 0);
    assert_eq!(pass.text_delta("é"), 1);
}

#[test]
fn what_a_pass_has_shown_is_any_of_its_signs() {
    let sign = [
        |pass: &mut Pass| {
            pass.text_deltas = 1;
        },
        |pass: &mut Pass| {
            pass.thinking_deltas = 1;
        },
        Pass::tool_invoked,
        |pass: &mut Pass| pass.text.push('a'),
        |pass: &mut Pass| pass.reasoning.push('a'),
    ];
    for set in sign {
        let mut pass = Pass::default();
        assert!(!pass.has_output());
        set(&mut pass);
        assert!(pass.has_output());
    }
    let mut pass = Pass::default();
    pass.tool_invoked();
    pass.tool_invoked();
    assert_eq!(pass.tool_invocations, 2);
}
