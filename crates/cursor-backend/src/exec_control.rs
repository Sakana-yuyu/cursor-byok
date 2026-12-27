//! Telling what a client's report on an exec means, and which exec it is
//! about (Go `service_exec.go`).

use std::time::SystemTime;

use crate::shell::{ShellEvent, ShellProgress};

/// What the client's control channel said, by the exec message it was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    StreamClose {
        id: u32,
    },
    Throw {
        id: u32,
    },
    Heartbeat {
        id: u32,
    },
    /// A control message this build does not know.
    Other,
}

impl Control {
    /// The exec message a control message is about.
    pub fn message_id(self) -> Option<u32> {
        match self {
            Self::StreamClose { id } | Self::Throw { id } | Self::Heartbeat { id } => Some(id),
            Self::Other => None,
        }
    }

    /// A heartbeat or close the client keeps sending after what it was
    /// about is gone is noise, not a protocol error.
    pub fn is_stale_noise(self) -> bool {
        matches!(self, Self::Heartbeat { .. } | Self::StreamClose { .. })
    }
}

/// Whether the exec's output arrives as a stream the client closes.
pub fn is_streaming_kind(kind: &str) -> bool {
    kind.trim() == "shell"
}

/// Whether a closing stream means a one-shot exec has to be recovered: it
/// answers in one message, which did not arrive.
pub fn recovers_on_stream_close(control: Control, kind: &str) -> bool {
    matches!(control, Control::StreamClose { .. }) && !is_streaming_kind(kind)
}

/// Whether a closing stream is watched for a shell: whether its command
/// ended is told after a while.
pub fn observes_shell_close(control: Control, kind: &str) -> bool {
    matches!(control, Control::StreamClose { .. }) && kind.trim() == "shell"
}

/// Whether a control message for an exec that is gone is let go: it is noise
/// or about an exec that was just completed.
pub fn ignores_missing_control(control: Control, recently_completed: impl Fn(u32) -> bool) -> bool {
    control.is_stale_noise() || control.message_id().is_some_and(recently_completed)
}

/// What a result said about an exec, as far as progress goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported<'a> {
    /// A shell stream event.
    Shell(&'a ShellEvent<'a>),
    /// A kind of result that finishes the exec, or hands over a subagent's.
    Result,
    /// Anything else: not progress.
    Nothing,
}

/// Whether what the client reported moves the exec forward, so that waiting
/// for it starts again.
pub fn has_effective_progress(reported: Reported<'_>, shell_output_delta: bool) -> bool {
    if shell_output_delta {
        return true;
    }
    match reported {
        Reported::Result => true,
        Reported::Nothing => false,
        Reported::Shell(event) => matches!(
            event,
            ShellEvent::Stdout(_)
                | ShellEvent::Stderr(_)
                | ShellEvent::Start
                | ShellEvent::Exit
                | ShellEvent::Rejected
                | ShellEvent::PermissionDenied
                | ShellEvent::Backgrounded
        ),
    }
}

/// Which exec a result is about: by its id if it has one, whatever its
/// message id says; otherwise by the message id. Of execs that share a
/// message id, the one with the least exec id (Go takes any).
pub fn select_exec<'a>(
    exec_id: &str,
    message_id: u32,
    execs: impl IntoIterator<Item = (&'a str, u32)>,
) -> Option<&'a str> {
    let exec_id = exec_id.trim();
    let mut execs = execs.into_iter();
    if !exec_id.is_empty() {
        return execs.find(|(id, _)| *id == exec_id).map(|(id, _)| id);
    }
    if message_id == 0 {
        return None;
    }
    execs
        .filter(|(_, message)| *message == message_id)
        .map(|(id, _)| id)
        .min()
}

/// Notes that the client's transport for a shell closed.
pub fn mark_transport_closed(shell: &mut ShellProgress, now: SystemTime) {
    shell.state = "transport_closed".into();
    shell.last_activity_at = Some(now);
}
