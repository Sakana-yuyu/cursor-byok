//! What a shell command shows as the client reports on it, written out from
//! Go's `applyExecProgress` and `applyExecControlProgress` (which need a whole
//! service to run).

use std::time::{Duration, SystemTime};

use cursor_backend::shell::{ShellControl, ShellEvent, ShellProgress};

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

#[test]
fn output_is_collected_and_counted() {
    let mut shell = ShellProgress::default();
    shell.apply(&ShellEvent::Start, at(1));
    assert_eq!(shell.state, "started");
    assert_eq!((shell.first_chunk_at, shell.chunk_count), (Some(at(1)), 0));

    shell.apply(&ShellEvent::Stdout("a"), at(2));
    shell.apply(&ShellEvent::Stderr("e"), at(3));
    shell.apply(&ShellEvent::Stdout("b"), at(4));
    assert_eq!(shell.state, "streaming");
    assert_eq!((shell.stdout.as_str(), shell.stderr.as_str()), ("ab", "e"));
    assert_eq!(shell.chunk_count, 3);
    assert_eq!(shell.first_chunk_at, Some(at(1)), "the first stays");
    assert_eq!(shell.last_activity_at, Some(at(4)));
}

#[test]
fn the_first_chunk_is_the_first_output_if_nothing_began_it() {
    for event in [ShellEvent::Stdout("x"), ShellEvent::Stderr("x")] {
        let mut shell = ShellProgress::default();
        shell.apply(&event, at(5));
        assert_eq!(shell.first_chunk_at, Some(at(5)));
        assert_eq!(shell.chunk_count, 1);
    }
    let mut shell = ShellProgress::default();
    shell.apply(&ShellEvent::Exit, at(5));
    assert_eq!(shell.first_chunk_at, None);
}

#[test]
fn each_report_names_the_state_it_leaves() {
    let cases = [
        (ShellEvent::Start, "started"),
        (ShellEvent::Backgrounded, "backgrounded"),
        (ShellEvent::Exit, "exited"),
        (ShellEvent::Rejected, "rejected"),
        (ShellEvent::PermissionDenied, "permission_denied"),
        (ShellEvent::SandboxUnsupported, "sandbox_unsupported"),
    ];
    for (event, state) in cases {
        let mut shell = ShellProgress {
            state: "streaming".into(),
            ..ShellProgress::default()
        };
        shell.apply(&event, at(9));
        assert_eq!(shell.state, state, "{event:?}");
        assert_eq!(shell.last_activity_at, Some(at(9)), "{event:?}");
        assert_eq!(shell.chunk_count, 0, "{event:?}");
    }
}

#[test]
fn a_hook_only_keeps_the_command_alive() {
    let mut shell = ShellProgress {
        state: "opened".into(),
        ..ShellProgress::default()
    };
    shell.apply(&ShellEvent::HookContext, at(3));
    assert_eq!(shell.state, "opened");
    assert_eq!(shell.last_activity_at, Some(at(3)));
    assert_eq!((shell.first_chunk_at, shell.chunk_count), (None, 0));
}

#[test]
fn what_is_not_known_changes_nothing() {
    let mut shell = ShellProgress::default();
    shell.apply(&ShellEvent::Other, at(3));
    shell.apply_control(ShellControl::Other, at(3));
    assert_eq!(shell, ShellProgress::default());
}

#[test]
fn the_control_channel_keeps_time_and_can_end_the_command() {
    let mut shell = ShellProgress {
        state: "streaming".into(),
        ..ShellProgress::default()
    };
    shell.apply_control(ShellControl::Heartbeat, at(7));
    assert_eq!(shell.last_activity_at, Some(at(7)));
    assert_eq!(shell.last_heartbeat_at, Some(at(7)));
    assert_eq!(shell.state, "streaming");

    shell.apply_control(ShellControl::StreamClose, at(8));
    assert_eq!(shell.last_activity_at, Some(at(8)));
    assert_eq!(shell.last_heartbeat_at, Some(at(7)));
    assert_eq!(shell.state, "streaming");

    shell.apply_control(ShellControl::Throw, at(9));
    assert_eq!(shell.last_activity_at, Some(at(9)));
    assert_eq!(shell.last_heartbeat_at, Some(at(7)));
    assert_eq!(shell.state, "throw");
}
