//! The order in which a tool call is checked before it is dispatched.

use cursor_backend::predispatch::{
    Call, Handler, Outcome, decide, opened_circuit_message, pre_dispatch_error_text,
};
use cursor_backend::shell_circuit::Circuit;
use cursor_backend::tool::{DOOM_LOOP_HARD_LIMIT, DOOM_LOOP_THRESHOLD, DoomLoopCounter, Route};
use cursor_proto::agent::v1::AgentMode;

fn call<'a>(tool: &'a str, signature: &'a str, mode: AgentMode, subagent: &'a str) -> Call<'a> {
    Call {
        tool_name: tool,
        signature,
        mode,
        subagent_type: subagent,
    }
}

fn open_circuit() -> Circuit {
    Circuit {
        open: true,
        rejection_class: "policy".into(),
        local_blocks: 2,
        ..Circuit::default()
    }
}

#[test]
fn an_open_circuit_blocks_shell_before_anything_is_counted() {
    let mut counter = DoomLoopCounter::default();
    for _ in 0..10 {
        let decision = decide(
            call(" Shell ", "s", AgentMode::Agent, ""),
            &open_circuit(),
            &mut counter,
        );
        match decision.outcome {
            Outcome::ShellBlocked(block) => assert_eq!(block.block_count, 3),
            other => panic!("{other:?}"),
        }
        assert_eq!(decision.notice, None);
    }
    // nothing was counted, so the first call after is the first
    let closed = decide(
        call("Shell", "s", AgentMode::Agent, ""),
        &Circuit::default(),
        &mut counter,
    );
    assert_eq!(closed.notice, None);
    // and only Shell is blocked
    let other = decide(
        call("Read", "r", AgentMode::Agent, ""),
        &open_circuit(),
        &mut counter,
    );
    assert!(matches!(other.outcome, Outcome::Proceed { .. }));
}

#[test]
fn a_call_repeated_often_enough_warns_and_then_stops_the_turn() {
    let mut counter = DoomLoopCounter::default();
    let mut notices = 0;
    for n in 1..DOOM_LOOP_HARD_LIMIT {
        let decision = decide(
            call("Read", "same", AgentMode::Agent, ""),
            &Circuit::default(),
            &mut counter,
        );
        assert!(matches!(decision.outcome, Outcome::Proceed { .. }), "{n}");
        if n == DOOM_LOOP_THRESHOLD {
            assert_eq!(
                decision.notice.as_deref(),
                Some("[检测到 Read 以相同参数连续调用 3 次，请先阅读上次工具结果并改变策略]")
            );
            notices += 1;
        } else {
            assert_eq!(decision.notice, None, "{n}");
        }
    }
    assert_eq!(notices, 1);
    let stop = decide(
        call("Read", "same", AgentMode::Agent, ""),
        &Circuit::default(),
        &mut counter,
    );
    assert_eq!(stop.notice, None);
    match stop.outcome {
        Outcome::RepeatStop(message) => {
            assert!(message.contains("连续调用 5 次，已中断本轮"), "{message}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_repeat_counter_runs_before_the_mode_check() {
    let mut counter = DoomLoopCounter::default();
    // GenerateImage is not offered in ask mode
    let mut last = None;
    for _ in 0..DOOM_LOOP_HARD_LIMIT {
        last = Some(decide(
            call("GenerateImage", "w", AgentMode::Ask, ""),
            &Circuit::default(),
            &mut counter,
        ));
    }
    assert!(matches!(last.unwrap().outcome, Outcome::RepeatStop(_)));
}

#[test]
fn the_warning_goes_with_a_call_the_mode_turns_away() {
    let mut counter = DoomLoopCounter::default();
    let mut last = None;
    for _ in 0..DOOM_LOOP_THRESHOLD {
        last = Some(decide(
            call("GenerateImage", "w", AgentMode::Ask, ""),
            &Circuit::default(),
            &mut counter,
        ));
    }
    let last = last.unwrap();
    assert!(last.notice.is_some());
    assert_eq!(
        last.outcome,
        Outcome::NotAllowed(
            "tool invocation is not enabled in mode AGENT_MODE_ASK: GenerateImage".into()
        )
    );
}

#[test]
fn polling_tools_are_not_counted() {
    let mut counter = DoomLoopCounter::default();
    for _ in 0..10 {
        let decision = decide(
            call("AwaitShell", "a", AgentMode::Agent, ""),
            &Circuit::default(),
            &mut counter,
        );
        assert!(matches!(decision.outcome, Outcome::Proceed { .. }));
        assert_eq!(decision.notice, None);
    }
}

#[test]
fn the_mode_message_names_the_tool_as_the_model_wrote_it() {
    let mut counter = DoomLoopCounter::default();
    let decision = decide(
        call(" Bogus ", "x", AgentMode::Plan, ""),
        &Circuit::default(),
        &mut counter,
    );
    assert_eq!(
        decision.outcome,
        Outcome::NotAllowed(
            "tool invocation is not enabled in mode AGENT_MODE_PLAN:  Bogus ".into()
        )
    );
}

#[test]
fn a_call_that_is_let_through_is_handed_to_its_handler() {
    let mut counter = DoomLoopCounter::default();
    let mut handler = |tool: &str, mode, sub: &str| match decide(
        call(tool, tool, mode, sub),
        &Circuit::default(),
        &mut counter,
    )
    .outcome
    {
        Outcome::Proceed {
            handler,
            readonly_shell_check,
        } => (handler, readonly_shell_check),
        other => panic!("{tool}: {other:?}"),
    };
    assert_eq!(
        handler("PatchEdit", AgentMode::Agent, ""),
        (Handler::PatchEdit, false)
    );
    assert_eq!(
        handler(" Write ", AgentMode::Agent, ""),
        (Handler::Write, false)
    );
    assert_eq!(
        handler("Shell", AgentMode::Agent, ""),
        (Handler::Route(Route::Exec), false)
    );
    assert_eq!(
        handler("AskQuestion", AgentMode::Agent, ""),
        (Handler::Route(Route::Interaction), false)
    );
    assert_eq!(
        handler("TodoWrite", AgentMode::Agent, ""),
        (Handler::Route(Route::LocalState), false)
    );
}

#[test]
fn only_an_inspect_subagent_in_plan_mode_has_its_shell_checked() {
    let mut counter = DoomLoopCounter::default();
    let mut check = |tool: &str, mode, sub: &str| {
        let mut sig = String::from(tool);
        sig.push_str(sub);
        match decide(
            call(tool, &sig, mode, sub),
            &Circuit::default(),
            &mut counter,
        )
        .outcome
        {
            Outcome::Proceed {
                readonly_shell_check,
                ..
            } => readonly_shell_check,
            other => panic!("{other:?}"),
        }
    };
    assert!(check("Shell", AgentMode::Plan, "inspect"));
    assert!(check(" Shell ", AgentMode::Plan, " x "));
    assert!(!check("Shell", AgentMode::Plan, ""));
    assert!(!check("Shell", AgentMode::Plan, "  "));
    assert!(!check("Shell", AgentMode::Agent, "inspect"));
    assert!(!check("Read", AgentMode::Plan, "inspect"));
}

#[test]
fn an_opened_circuit_adds_its_guidance() {
    let message = opened_circuit_message("nope");
    assert!(message.starts_with("nope. Do not retry this Shell command this turn"));
    assert!(message.ends_with("use Read/Grep/Glob instead or report the blocker"));
}

#[test]
fn a_failed_call_is_reported_by_tool_and_cause() {
    assert_eq!(
        pre_dispatch_error_text(" Read ", " no such file ", false),
        "Read error: no such file"
    );
    assert_eq!(
        pre_dispatch_error_text("", "", false),
        "Tool error: unknown error"
    );
    assert_eq!(
        pre_dispatch_error_text("Grep", "bad json", true),
        "Grep error: bad json。请修正参数后重试（参考该工具的参数结构说明）"
    );
}
