//! How reports on an exec are told apart, written out from Go's
//! `service_exec.go` (the decisions sit in functions that need a whole service).

use std::time::{Duration, SystemTime};

use cursor_backend::exec_control::{
    Control, Reported, has_effective_progress, ignores_missing_control, is_streaming_kind,
    mark_transport_closed, observes_shell_close, recovers_on_stream_close, select_exec,
};
use cursor_backend::shell::{ShellEvent, ShellProgress};

const CLOSE: Control = Control::StreamClose { id: 3 };

#[test]
fn a_control_message_knows_its_exec_and_whether_it_is_noise() {
    assert_eq!(CLOSE.message_id(), Some(3));
    assert_eq!(Control::Throw { id: 4 }.message_id(), Some(4));
    assert_eq!(Control::Heartbeat { id: 5 }.message_id(), Some(5));
    assert_eq!(Control::Other.message_id(), None);
    assert!(CLOSE.is_stale_noise() && Control::Heartbeat { id: 1 }.is_stale_noise());
    assert!(!Control::Throw { id: 1 }.is_stale_noise() && !Control::Other.is_stale_noise());
}

#[test]
fn only_a_shell_streams() {
    assert!(is_streaming_kind(" shell "));
    assert!(!is_streaming_kind("read") && !is_streaming_kind(""));
}

#[test]
fn a_closing_stream_recovers_one_shot_execs_and_watches_shells() {
    assert!(recovers_on_stream_close(CLOSE, "read"));
    assert!(!recovers_on_stream_close(CLOSE, "shell"));
    assert!(!recovers_on_stream_close(Control::Throw { id: 3 }, "read"));
    assert!(observes_shell_close(CLOSE, " shell "));
    assert!(!observes_shell_close(CLOSE, "read"));
    assert!(!observes_shell_close(Control::Heartbeat { id: 3 }, "shell"));
}

#[test]
fn a_missing_exec_is_let_go_for_noise_or_a_recent_completion() {
    let none = |_: u32| false;
    assert!(ignores_missing_control(CLOSE, none));
    assert!(ignores_missing_control(Control::Heartbeat { id: 1 }, none));
    assert!(!ignores_missing_control(Control::Throw { id: 1 }, none));
    assert!(!ignores_missing_control(Control::Other, |_| true));
    assert!(ignores_missing_control(Control::Throw { id: 7 }, |id| id == 7));
    assert!(!ignores_missing_control(Control::Throw { id: 7 }, |id| id == 8));
}

#[test]
fn progress_is_output_or_a_result_or_a_shell_turning_point() {
    use ShellEvent::*;
    for event in [
        Stdout("x"),
        Stderr("x"),
        Start,
        Exit,
        Rejected,
        PermissionDenied,
        Backgrounded,
    ] {
        assert!(
            has_effective_progress(Reported::Shell(&event), false),
            "{event:?}"
        );
    }
    for event in [HookContext, SandboxUnsupported, Other] {
        assert!(
            !has_effective_progress(Reported::Shell(&event), false),
            "{event:?}"
        );
        assert!(
            has_effective_progress(Reported::Shell(&event), true),
            "{event:?}"
        );
    }
    assert!(has_effective_progress(Reported::Result, false));
    assert!(!has_effective_progress(Reported::Nothing, false));
    assert!(has_effective_progress(Reported::Nothing, true));
}

#[test]
fn an_exec_is_found_by_its_id_else_by_its_message() {
    let execs = [("b", 5), ("a", 5), ("c", 6)];
    assert_eq!(select_exec(" c ", 5, execs), Some("c"), "the id wins");
    assert_eq!(select_exec("zz", 5, execs), None, "no falling back");
    assert_eq!(select_exec("", 6, execs), Some("c"));
    assert_eq!(select_exec("  ", 5, execs), Some("a"));
    assert_eq!(select_exec("", 0, execs), None);
    assert_eq!(select_exec("", 9, execs), None);
}

#[test]
fn a_closed_transport_is_noted() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
    let mut shell = ShellProgress::default();
    mark_transport_closed(&mut shell, now);
    assert_eq!(shell.state, "transport_closed");
    assert_eq!(shell.last_activity_at, Some(now));
}

#[test]
fn a_message_id_of_zero_names_nothing() {
    assert_eq!(select_exec("", 0, [("a", 0)]), None);
}
