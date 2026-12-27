//! What is tried when a provider pass ends, and in what order.

use cursor_backend::control::ProviderAction;
use cursor_backend::done::{
    DoneAttempt, DoneFacts, ErrorAttempt, ErrorFacts, Provider400, done_plan, error_plan,
    existing_completion_action, finish_existing_completion, is_context_length_exceeded,
    is_max_output_tokens_truncation, is_policy_blocked,
};
use cursor_backend::turn::{Disposition, PendingCompletion, Usage};
use serde_json::Value;

#[test]
fn the_predicates_match_go() {
    let golden = include_str!("golden/done.jsonl");
    let mut rows = 0;
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let text = row["text"].as_str().unwrap();
        match row["op"].as_str().unwrap() {
            "reason" => {
                assert_eq!(
                    is_max_output_tokens_truncation(text),
                    row["truncated"].as_bool().unwrap(),
                    "{line}"
                );
                assert_eq!(
                    is_policy_blocked(text),
                    row["blocked"].as_bool().unwrap(),
                    "{line}"
                );
            }
            "overflow" => {
                if row["nil"].as_bool() != Some(true) {
                    assert_eq!(
                        is_context_length_exceeded(text),
                        row["out"].as_bool().unwrap(),
                        "{line}"
                    );
                }
            }
            other => panic!("{other}"),
        }
        rows += 1;
    }
    assert_eq!(rows, 29);
}

fn error() -> ErrorFacts<'static> {
    ErrorFacts {
        provider_pass: 1,
        ..ErrorFacts::default()
    }
}

#[test]
fn a_pass_that_ended_with_an_error_tries_the_ways_out_in_order() {
    use ErrorAttempt::*;
    // A plain error: narrow the budget, try the stream again, and fail.
    assert_eq!(
        error_plan(&error()),
        [NarrowBudget, RetryStream, FailUnknown]
    );
    // Every kind that applies, in the order that Go goes through them.
    let all = ErrorFacts {
        context_length_exceeded: true,
        max_tokens_exceeded: true,
        provider400: Some(Provider400::ToolSchema),
        provider_terminal: true,
        ..error()
    };
    assert_eq!(
        error_plan(&all),
        [
            NarrowBudget,
            CompactOverflow,
            LowerMaxTokens,
            Retry400(Provider400::ToolSchema),
            RetryStream,
            CloseWithProviderError { end_turn: true },
        ]
    );
    // A tool was asked for: no narrowing, no 400 retry, and the turn is not
    // ended by the error.
    let with_tool = ErrorFacts {
        had_tool: true,
        ..all
    };
    assert_eq!(
        error_plan(&with_tool),
        [
            CompactOverflow,
            LowerMaxTokens,
            RetryStream,
            CloseWithProviderError { end_turn: false },
        ]
    );
}

#[test]
fn a_pass_that_is_over_or_unfit_is_not_tried_again() {
    let over = ErrorFacts {
        interrupted_or_over: true,
        budget_invalid: true,
        context_length_exceeded: true,
        ..error()
    };
    assert_eq!(error_plan(&over), [ErrorAttempt::Ignore]);
    let unfit = ErrorFacts {
        budget_invalid: true,
        context_length_exceeded: true,
        ..error()
    };
    assert_eq!(error_plan(&unfit), [ErrorAttempt::FailBudgetInvalid]);
}

#[test]
fn lowering_max_tokens_and_the_400_retry_need_nothing_shown_yet() {
    use ErrorAttempt::*;
    let facts = |text, reasoning, signature, summary_len, pass| ErrorFacts {
        max_tokens_exceeded: true,
        provider400: Some(Provider400::ContentExists),
        text,
        reasoning,
        signature,
        summary_len,
        provider_pass: pass,
        ..ErrorFacts::default()
    };
    // Whitespace is nothing for the 400 retry; for max_tokens only empty is.
    let blank = error_plan(&facts(" \n", " ", "\t", 0, 1));
    assert_eq!(
        blank,
        [
            NarrowBudget,
            Retry400(Provider400::ContentExists),
            RetryStream,
            FailUnknown
        ]
    );
    assert!(error_plan(&facts("", "", "", 0, 1)).contains(&LowerMaxTokens));
    assert!(!error_plan(&facts(" ", "", "", 0, 1)).contains(&LowerMaxTokens));
    for shown in [
        facts("a", "", "", 0, 1),
        facts("", "r", "", 0, 1),
        facts("", "", "s", 0, 1),
        facts("", "", "", 1, 1),
        facts("", "", "", 0, 2),
        facts("", "", "", 0, 0),
    ] {
        assert!(
            !error_plan(&shown)
                .iter()
                .any(|attempt| matches!(attempt, Retry400(_))),
            "{shown:?}"
        );
    }
}

fn done() -> DoneFacts<'static> {
    DoneFacts {
        finish_reason: "stop",
        text: "hello",
        ..DoneFacts::default()
    }
}

#[test]
fn a_pass_that_ended_well_with_things_waiting_waits_for_the_client() {
    let waiting = DoneFacts {
        pending_bridges: 2,
        finish_reason: "tool_use",
        ..done()
    };
    assert_eq!(
        done_plan(&waiting),
        [DoneAttempt::WaitForClient {
            awaiting_user: false,
            disposition: Disposition::ResumeAfterExternal
        }]
    );
    // A question for the user ends the turn when answered.
    let asking = DoneFacts {
        awaiting_user: true,
        had_tool: true,
        ..waiting
    };
    assert_eq!(
        done_plan(&asking),
        [DoneAttempt::WaitForClient {
            awaiting_user: true,
            disposition: Disposition::CompleteAfterExternal
        }]
    );
    let stopped = DoneFacts {
        finish_reason: "stop",
        ..waiting
    };
    assert_eq!(
        done_plan(&stopped),
        [DoneAttempt::WaitForClient {
            awaiting_user: false,
            disposition: Disposition::CompleteAfterExternal
        }]
    );
}

#[test]
fn a_completion_that_was_left_is_carried_out_before_anything_else() {
    for disposition in [
        Disposition::ResumeAfterExternal,
        Disposition::CompleteAfterExternal,
        Disposition::None,
    ] {
        let facts = DoneFacts {
            existing_completion: Some(disposition),
            had_tool: true,
            finish_reason: "tool_use",
            ..done()
        };
        assert_eq!(
            done_plan(&facts),
            [DoneAttempt::ExistingCompletion { disposition }]
        );
    }
    assert_eq!(
        existing_completion_action(Disposition::ResumeAfterExternal),
        ProviderAction::Resume
    );
    assert_eq!(
        existing_completion_action(Disposition::CompleteAfterExternal),
        ProviderAction::None
    );
}

#[test]
fn what_is_missing_from_a_left_completion_is_filled_in_from_this_pass() {
    let usage = Usage {
        input_tokens: 5,
        ..Usage::default()
    };
    let bare = PendingCompletion {
        model_call_id: " ".into(),
        usage: Usage {
            output_tokens: 9,
            ..Usage::default()
        },
        ..PendingCompletion::default()
    };
    let done = finish_existing_completion(&bare, "m2", 4, usage.clone());
    assert_eq!(
        (done.model_call_id.as_str(), done.provider_pass, done.usage),
        ("m2", 4, usage.clone())
    );
    let full = PendingCompletion {
        model_call_id: "m1".into(),
        provider_pass: 2,
        ..PendingCompletion::default()
    };
    let done = finish_existing_completion(&full, "m2", 4, usage);
    assert_eq!((done.model_call_id.as_str(), done.provider_pass), ("m1", 2));
}

#[test]
fn a_pass_that_asked_for_tools_is_gone_on_from_unless_it_was_blocked_or_ended_the_turn() {
    use DoneAttempt::*;
    let tools = DoneFacts {
        had_tool: true,
        ..done()
    };
    assert_eq!(done_plan(&tools), [SubagentEmptyStop, ResumeAfterTools]);
    let said_so = DoneFacts {
        finish_reason: "function_call",
        ..done()
    };
    assert_eq!(done_plan(&said_so), [SubagentEmptyStop, ResumeAfterTools]);
    let ended = DoneFacts {
        terminal_tool: true,
        ..tools
    };
    assert_eq!(done_plan(&ended), [SubagentEmptyStop, Complete]);
    for reason in ["content_filter", "Refusal"] {
        let blocked = DoneFacts {
            finish_reason: reason,
            ..tools
        };
        assert_eq!(done_plan(&blocked), [SubagentEmptyStop, Complete]);
    }
    assert_eq!(done_plan(&done()), [SubagentEmptyStop, Complete]);
}

#[test]
fn a_reply_cut_at_the_limit_is_recovered_or_continued() {
    use DoneAttempt::*;
    let cut = DoneFacts {
        finish_reason: "length",
        text: " \n",
        ..done()
    };
    assert_eq!(
        done_plan(&cut),
        [SubagentEmptyStop, RecoverEmptyTruncation, Complete]
    );
    let with_text = DoneFacts {
        text: "partial",
        ..cut
    };
    assert_eq!(
        done_plan(&with_text),
        [SubagentEmptyStop, ContinueOutput, FailTruncated]
    );
    // A tool in the cut reply is gone on from, not recovered.
    let tool = DoneFacts {
        had_tool: true,
        ..with_text
    };
    assert_eq!(done_plan(&tool), [SubagentEmptyStop, ResumeAfterTools]);
    // The same truncation after a left completion is carried out by it.
    let left = DoneFacts {
        existing_completion: Some(Disposition::CompleteAfterExternal),
        ..with_text
    };
    assert_eq!(
        done_plan(&left),
        [ExistingCompletion {
            disposition: Disposition::CompleteAfterExternal
        }]
    );
}

#[test]
fn one_thing_waiting_is_enough_and_a_turn_ended_by_a_tool_is_not_recovered() {
    use DoneAttempt::*;
    let one = DoneFacts {
        pending_bridges: 1,
        ..done()
    };
    assert!(matches!(done_plan(&one)[..], [WaitForClient { .. }]));
    let ended = DoneFacts {
        had_tool: true,
        terminal_tool: true,
        finish_reason: "length",
        text: "",
        ..done()
    };
    assert_eq!(done_plan(&ended), [SubagentEmptyStop, Complete]);
    // A pass of -1 is not 0: what was set is kept.
    let odd = PendingCompletion {
        provider_pass: -1,
        ..PendingCompletion::default()
    };
    assert_eq!(
        finish_existing_completion(&odd, "m", 3, Usage::default()).provider_pass,
        -1
    );
}
