//! What is done with an exec's result, written out from Go's
//! `handleExecResult` (which needs a whole service to run).

use cursor_backend::exec_result::{
    Finished, Missing, MissingFacts, Record, identity_mismatch, plan,
};

#[test]
fn a_result_for_no_exec_is_taken_in_the_order_things_know_it() {
    let all = MissingFacts {
        subagent: true,
        background_shell: true,
        shell: true,
        recently_completed: true,
    };
    assert_eq!(Missing::decide(all), Missing::AbsorbedSubagent);
    let all = MissingFacts {
        subagent: false,
        ..all
    };
    assert_eq!(Missing::decide(all), Missing::AbsorbedBackgroundShell);
    let all = MissingFacts {
        background_shell: false,
        ..all
    };
    assert_eq!(Missing::decide(all), Missing::AbsorbedShell);
    let all = MissingFacts {
        shell: false,
        ..all
    };
    assert_eq!(Missing::decide(all), Missing::Ignored);
    assert_eq!(Missing::decide(MissingFacts::default()), Missing::NotFound);
    assert_eq!(Missing::NOT_FOUND_ERROR, "pending exec not found");
}

#[test]
fn only_a_different_message_id_under_a_known_exec_id_is_noted() {
    assert!(identity_mismatch("e", 2, 1));
    assert!(!identity_mismatch("e", 1, 1));
    assert!(!identity_mismatch(" ", 2, 1));
    assert!(!identity_mismatch("e", 0, 1));
    assert!(!identity_mismatch("e", 2, 0));
}

fn base() -> Finished<'static> {
    Finished {
        kind: "read",
        result_tool_call_id: "rc",
        pending_tool_call_id: "pc",
        ..Finished::default()
    }
}

#[test]
fn a_result_is_recorded_as_the_client_described_it_or_as_text() {
    let described = Finished {
        has_tool_call: true,
        payload: "x",
        ..base()
    };
    assert_eq!(plan(described).record, Record::Call { tool_call_id: "rc" });
    let text = Finished {
        payload: " x ",
        ..base()
    };
    assert_eq!(plan(text).record, Record::Payload { tool_call_id: "pc" });
    let blank = Finished {
        payload: " \n",
        ..base()
    };
    assert_eq!(plan(blank).record, Record::Nothing);
}

#[test]
fn shells_are_counted_and_may_be_remembered_as_backgrounded() {
    let shell = Finished {
        kind: " shell ",
        shell_backgrounded: true,
        ..base()
    };
    let planned = plan(shell);
    assert!(planned.count_shell_rejection);
    assert_eq!(planned.background_shell_call, Some("rc"));
    let no_result_id = Finished {
        result_tool_call_id: " ",
        ..shell
    };
    assert_eq!(plan(no_result_id).background_shell_call, Some("pc"));
    let no_id = Finished {
        result_tool_call_id: "",
        pending_tool_call_id: "",
        ..shell
    };
    assert_eq!(plan(no_id).background_shell_call, None);
    let foreground = Finished {
        shell_backgrounded: false,
        ..shell
    };
    assert_eq!(plan(foreground).background_shell_call, None);
    let other = Finished {
        kind: "read",
        shell_backgrounded: true,
        ..base()
    };
    let planned = plan(other);
    assert!(!planned.count_shell_rejection);
    assert_eq!(planned.background_shell_call, None);
}

#[test]
fn a_subagent_ends_and_a_pre_compact_hook_is_not_recorded() {
    let subagent = Finished {
        kind: "subagent",
        subagent_failed: true,
        ..base()
    };
    assert_eq!(plan(subagent).subagent_ended, Some(true));
    let done = Finished {
        subagent_failed: false,
        ..subagent
    };
    assert_eq!(plan(done).subagent_ended, Some(false));
    assert_eq!(plan(base()).subagent_ended, None);

    let hook = Finished {
        kind: "execute_hook_pre_compact",
        has_tool_call: true,
        payload: "x",
        ..base()
    };
    let planned = plan(hook);
    assert!(planned.pre_compact_hook);
    assert_eq!(planned.record, Record::Nothing);
    assert!(!plan(base()).pre_compact_hook);
}
