//! What a turn remembers while it waits for the client (Go `actor.go`).
//!
//! The pure rules of the turn runtime: how the completion a provider pass
//! leaves behind is merged with the one already there, what happens to it once
//! the client's results are in, and the names the stream's timers go by.

/// What is done with a provider pass's end once the tools it asked for are
/// answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Disposition {
    /// Not decided yet.
    #[default]
    None,
    /// Call the provider again with the results.
    ResumeAfterExternal,
    /// The turn is over.
    CompleteAfterExternal,
}

impl Disposition {
    /// The name Go writes it under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::ResumeAfterExternal => "resume_after_external",
            Self::CompleteAfterExternal => "complete_after_external",
        }
    }

    /// What follows once the client's results are in. A forced completion
    /// wins; otherwise the provider is called again when it asked for a tool,
    /// or said it would.
    pub fn for_external_results(
        finish_reason: &str,
        force_complete: bool,
        had_tool_invocation: bool,
    ) -> Self {
        if force_complete {
            Self::CompleteAfterExternal
        } else if had_tool_invocation || resumes_after_tool_results(finish_reason) {
            Self::ResumeAfterExternal
        } else {
            Self::CompleteAfterExternal
        }
    }

    /// Two decisions about one pass: finishing beats resuming, and with
    /// neither said the turn finishes.
    fn merge(self, incoming: Self) -> Self {
        if self == Self::CompleteAfterExternal || incoming == Self::CompleteAfterExternal {
            Self::CompleteAfterExternal
        } else if self == Self::ResumeAfterExternal || incoming == Self::ResumeAfterExternal {
            Self::ResumeAfterExternal
        } else {
            Self::CompleteAfterExternal
        }
    }
}

/// Whether the provider's own reason for stopping means it wants the tool
/// results (Go `shouldResumeAfterToolResults`).
pub fn resumes_after_tool_results(finish_reason: &str) -> bool {
    matches!(
        finish_reason.trim(),
        "tool_use" | "tool_calls" | "function_call"
    )
}

/// The token counts of a pass.
///
/// Go's snapshot also names the provider and model that were called; those are
/// carried alongside by the code that reports usage and play no part in
/// merging.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub usage_present: bool,
    pub cache_read_present: bool,
    pub cache_write_present: bool,
}

impl Usage {
    /// Whether any tokens were counted.
    pub fn has_any(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
    }
}

/// The end of a provider pass that waits for the client's results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingCompletion {
    pub conversation_id: String,
    pub request_id: String,
    pub turn_seq: i64,
    pub model_call_id: String,
    pub provider_pass: i32,
    pub usage: Usage,
    pub disposition: Disposition,
}

impl PendingCompletion {
    /// Folds a later pass's end into the one that is already waiting: what
    /// was already known stays, what was missing is filled in, and counted
    /// usage is replaced.
    pub fn merged(existing: Option<&Self>, mut incoming: Self) -> Self {
        let Some(existing) = existing else {
            if incoming.disposition == Disposition::None {
                incoming.disposition = Disposition::CompleteAfterExternal;
            }
            return incoming;
        };
        let mut merged = existing.clone();
        if merged.conversation_id.is_empty() && !incoming.conversation_id.is_empty() {
            merged.conversation_id = incoming.conversation_id;
        }
        if merged.request_id.is_empty() && !incoming.request_id.is_empty() {
            merged.request_id = incoming.request_id;
        }
        if merged.turn_seq <= 0 && incoming.turn_seq > 0 {
            merged.turn_seq = incoming.turn_seq;
        }
        if merged.model_call_id.trim().is_empty() && !incoming.model_call_id.trim().is_empty() {
            merged.model_call_id = incoming.model_call_id;
        }
        if merged.provider_pass == 0 {
            merged.provider_pass = incoming.provider_pass;
        }
        if incoming.usage.has_any() {
            merged.usage = incoming.usage;
        }
        merged.disposition = merged.disposition.merge(incoming.disposition);
        merged
    }
}

/// The timers a stream can have running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerKind {
    NonStreamingRecovery,
    InteractionTimeout,
    ShellForeground,
    ShellTransportClose,
    CheckpointBlobs,
    OrphanCancel,
    TurnStale,
    ProviderRetry,
    ExecWatchdog,
}

impl TimerKind {
    /// The name Go writes it under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NonStreamingRecovery => "non_streaming_recovery",
            Self::InteractionTimeout => "interaction_timeout",
            Self::ShellForeground => "shell_foreground",
            Self::ShellTransportClose => "shell_transport_close",
            Self::CheckpointBlobs => "checkpoint_blobs",
            Self::OrphanCancel => "orphan_cancel",
            Self::TurnStale => "turn_stale",
            Self::ProviderRetry => "provider_retry",
            Self::ExecWatchdog => "exec_watchdog",
        }
    }

    /// The key a timer is kept under: its kind, and the exec it is for when
    /// there is one, so each exec has its own.
    pub fn key(self, exec_id: &str) -> String {
        match exec_id.trim() {
            "" => self.as_str().to_owned(),
            exec => format!("{}:{exec}", self.as_str()),
        }
    }
}

/// What an exec that a timer is about looks like now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecNow<'a> {
    pub message_id: u32,
    pub stream_state: &'a str,
}

/// What a timer that went off asks of the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerRoute {
    /// Nothing: what it was for has moved on.
    Ignore,
    /// A one-shot exec whose stream closed without an answer.
    RecoverNonStreamingExec,
    /// A shell that ran past its foreground deadline.
    RecoverShellForeground,
    /// A shell whose transport closed without a final word.
    RecoverShellTransportClosed,
    ExecWatchdog,
    InteractionTimeout,
    TurnStale,
    ProviderRetry,
    CheckpointBlobs,
    OrphanCancel,
}

impl TimerKind {
    /// What to do when the timer goes off. Recovering an exec only makes
    /// sense if it is still the one the timer was set for, and still stuck
    /// where the close left it; a shell's is also over once the stream is.
    pub fn route(
        self,
        exec: Option<ExecNow<'_>>,
        timer_message_id: u32,
        stream_over: bool,
    ) -> TimerRoute {
        let stuck = || {
            exec.is_some_and(|exec| {
                exec.message_id == timer_message_id && exec.stream_state == "transport_closed"
            })
        };
        match self {
            Self::NonStreamingRecovery if stuck() => TimerRoute::RecoverNonStreamingExec,
            Self::ShellTransportClose if stuck() && !stream_over => {
                TimerRoute::RecoverShellTransportClosed
            }
            Self::NonStreamingRecovery | Self::ShellTransportClose => TimerRoute::Ignore,
            Self::ShellForeground => TimerRoute::RecoverShellForeground,
            Self::ExecWatchdog => TimerRoute::ExecWatchdog,
            Self::InteractionTimeout => TimerRoute::InteractionTimeout,
            Self::TurnStale => TimerRoute::TurnStale,
            Self::ProviderRetry => TimerRoute::ProviderRetry,
            Self::CheckpointBlobs => TimerRoute::CheckpointBlobs,
            Self::OrphanCancel => TimerRoute::OrphanCancel,
        }
    }
}
