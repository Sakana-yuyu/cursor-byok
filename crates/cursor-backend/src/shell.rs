//! What a shell command the client is running has shown so far (Go
//! `applyExecProgress` and `applyExecControlProgress`).

use std::time::SystemTime;

/// What the client said about a running shell command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent<'a> {
    Stdout(&'a str),
    Stderr(&'a str),
    Start,
    Backgrounded,
    Exit,
    Rejected,
    PermissionDenied,
    /// Extra context a hook added as the command began.
    HookContext,
    SandboxUnsupported,
    /// An event this build does not know.
    Other,
}

/// What the client's control channel said about a running shell command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellControl {
    Heartbeat,
    StreamClose,
    Throw,
    Other,
}

/// How far a shell command has got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellProgress {
    /// Empty until the client says anything; later `started`, `streaming`,
    /// `backgrounded`, `exited`, `rejected`, `permission_denied`,
    /// `sandbox_unsupported` or `throw`.
    pub state: String,
    pub first_chunk_at: Option<SystemTime>,
    pub chunk_count: u32,
    pub last_activity_at: Option<SystemTime>,
    pub last_heartbeat_at: Option<SystemTime>,
    pub stdout: String,
    pub stderr: String,
}

impl ShellProgress {
    fn first_chunk(&mut self, now: SystemTime) {
        self.first_chunk_at.get_or_insert(now);
    }

    fn chunk(&mut self, now: SystemTime) {
        self.first_chunk(now);
        self.chunk_count += 1;
        self.state = "streaming".into();
    }

    /// Takes in what the client said. Output is added to what came before.
    pub fn apply(&mut self, event: &ShellEvent<'_>, now: SystemTime) {
        match event {
            ShellEvent::Stdout(data) => {
                self.chunk(now);
                self.stdout.push_str(data);
            }
            ShellEvent::Stderr(data) => {
                self.chunk(now);
                self.stderr.push_str(data);
            }
            ShellEvent::Start => {
                self.first_chunk(now);
                self.state = "started".into();
            }
            ShellEvent::Backgrounded => self.state = "backgrounded".into(),
            ShellEvent::Exit => self.state = "exited".into(),
            ShellEvent::Rejected => self.state = "rejected".into(),
            ShellEvent::PermissionDenied => self.state = "permission_denied".into(),
            ShellEvent::SandboxUnsupported => self.state = "sandbox_unsupported".into(),
            // Only keeps the command alive: the state is what the stream
            // closing is judged by.
            ShellEvent::HookContext => {}
            ShellEvent::Other => return,
        }
        self.last_activity_at = Some(now);
    }

    /// Takes in what the control channel said.
    pub fn apply_control(&mut self, control: ShellControl, now: SystemTime) {
        match control {
            ShellControl::Heartbeat => {
                self.last_activity_at = Some(now);
                self.last_heartbeat_at = Some(now);
            }
            ShellControl::StreamClose => self.last_activity_at = Some(now),
            ShellControl::Throw => {
                self.last_activity_at = Some(now);
                self.state = "throw".into();
            }
            ShellControl::Other => {}
        }
    }
}
