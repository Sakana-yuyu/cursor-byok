//! When a turn that waits for the client is taken for stuck, and when a stream
//! whose client has gone is given up on (Go `turn_stale.go` and the timer
//! cases of `actor.go`).
//!
//! The deciding is here; what follows from a decision (synthetic results,
//! cancelling, scheduling) is for the caller.

use std::time::{Duration, Instant};

use crate::broker::{Phase, Status};
use crate::pending::resumes_after_interaction;

/// The shortest time a turn may wait before it is looked at.
pub const TURN_STALE_MIN_DELAY: Duration = Duration::from_secs(30);
/// How long a turn waits when nothing is configured.
pub const DEFAULT_TURN_STALE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the real result is given to arrive once the turn was taken for
/// stuck the first time.
pub const TURN_STALE_GRACE: Duration = Duration::from_secs(60);
/// How long to wait before looking again at a stream whose client is gone but
/// whose work goes on.
pub const ORPHAN_CANCEL_RECHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How often a stream whose client is gone may be let be before it is given up
/// on.
pub const ORPHAN_CANCEL_MAX_DEFERRALS: u32 = 12;

/// What the watchdog of a turn that waits for the client knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watchdog {
    /// When the turn was first taken for stuck: it is in its period of grace.
    pub grace_started_at: Option<Instant>,
    /// How often a stream whose client is gone was let be.
    pub orphan_deferrals: u32,
}

/// What a turn that waits for the client looks like when the watchdog goes
/// off.
#[derive(Clone, Copy, Debug)]
pub struct TurnState {
    pub phase: Phase,
    pub status: Status,
    pub provider_active: bool,
    /// Work handed to subagents is progress.
    pub delegation_active: bool,
    /// A question waits for the user, who may take as long as they like.
    pub awaiting_user: bool,
}

/// What to do when the watchdog of a waiting turn goes off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStale {
    /// Nothing is wrong. `rearm`: the turn still waits, so the watchdog is set
    /// again.
    Leave { rearm: bool },
    /// Stuck for the first time: give the real result a minute more.
    EnterGrace,
    /// Stuck for good: answer for the execs that never did and go on.
    ForceComplete,
}

impl Watchdog {
    /// How long the watchdog of a waiting turn is set for: what is configured,
    /// but at least 30 seconds, and the period of grace once there is one.
    /// `configured` is `None` when nothing can be asked.
    pub fn turn_stale_delay(&self, configured: Option<Duration>) -> Duration {
        let Some(configured) = configured else {
            return DEFAULT_TURN_STALE_TIMEOUT;
        };
        if self.grace_started_at.is_some() {
            return TURN_STALE_GRACE;
        }
        configured.max(TURN_STALE_MIN_DELAY)
    }

    /// The watchdog went off. Only a turn that really waits, with nothing
    /// running and nobody to wait for but the client, is stuck; the first time
    /// it is given grace, the second it is completed by force.
    pub fn turn_stale(&mut self, turn: &TurnState, now: Instant) -> TurnStale {
        let waiting = turn.phase == Phase::WaitingExternal;
        if turn.status.is_terminal()
            || turn.provider_active
            || turn.delegation_active
            || turn.awaiting_user
            || !waiting
        {
            return TurnStale::Leave {
                rearm: waiting && !turn.status.is_terminal(),
            };
        }
        if self.grace_started_at.is_none() {
            self.grace_started_at = Some(now);
            return TurnStale::EnterGrace;
        }
        TurnStale::ForceComplete
    }

    /// The turn left its wait: the grace is over.
    pub fn left_waiting(&mut self) {
        self.grace_started_at = None;
    }

    /// The watchdog of a stream whose client has gone went off.
    pub fn orphan_cancel(&mut self, stream: &OrphanState) -> OrphanCancel {
        if stream.subscribers > 0 || stream.status.is_terminal() {
            return OrphanCancel::Ignore;
        }
        if stream.provider_active || stream.pending_work > 0 || stream.delegation_active {
            self.orphan_deferrals += 1;
            if self.orphan_deferrals <= ORPHAN_CANCEL_MAX_DEFERRALS {
                return OrphanCancel::Defer {
                    deferrals: self.orphan_deferrals,
                };
            }
            return OrphanCancel::GiveUp {
                deferrals: self.orphan_deferrals,
            };
        }
        OrphanCancel::Cancel
    }
}

/// A stream whose client may be gone.
#[derive(Clone, Copy, Debug)]
pub struct OrphanState {
    pub subscribers: usize,
    pub status: Status,
    pub provider_active: bool,
    /// Execs and questions waiting for the client.
    pub pending_work: usize,
    pub delegation_active: bool,
}

/// What to do about a stream whose client may be gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrphanCancel {
    /// The client is back, or the stream is over.
    Ignore,
    /// The work goes on: look again in ten minutes.
    Defer { deferrals: u32 },
    /// The client stayed away too long: end the stream as interrupted, not as
    /// canceled, for a cancelled turn is taken back out of what the model saw.
    GiveUp { deferrals: u32 },
    /// Nothing runs: cancel it.
    Cancel,
}

/// Whether to set the watchdog of a stream whose client left. Not for one
/// that was only opened and has nothing, nor one that is over.
pub fn watch_for_orphan(stream: &StreamShape) -> bool {
    let placeholder = stream.conversation_id.trim().is_empty()
        && !stream.provider_active
        && stream.pending_execs == 0
        && stream.pending_interactions == 0
        && stream.backlog == 0;
    !(placeholder || stream.status.is_terminal())
}

/// What a stream holds.
#[derive(Clone, Copy, Debug)]
pub struct StreamShape<'a> {
    pub conversation_id: &'a str,
    pub status: Status,
    pub provider_active: bool,
    pub pending_execs: usize,
    pub pending_interactions: usize,
    pub backlog: usize,
}

/// Whether any question that waits is one the turn does not go on from by
/// itself.
pub fn awaiting_user<'a>(kinds: impl IntoIterator<Item = &'a str>) -> bool {
    kinds
        .into_iter()
        .any(|kind| !resumes_after_interaction(kind))
}

/// Execs that run for long with a watchdog of their own: they are not
/// completed by force when the turn is taken for stuck.
pub fn is_turn_stale_protected(exec_kind: &str) -> bool {
    matches!(exec_kind.trim(), "subagent" | "delegation_aggregate")
}

/// Whether any exec is work handed to subagents.
pub fn has_delegation_aggregate<'a>(exec_kinds: impl IntoIterator<Item = &'a str>) -> bool {
    exec_kinds
        .into_iter()
        .any(|kind| kind.trim() == "delegation_aggregate")
}

/// Whether the timer that goes off after a non-streaming exec's transport
/// closed still has something to do: the exec is pending still, it is the
/// same message, and the transport is closed.
pub fn transport_close_pending(current: Option<(u32, &str)>, timer_message_id: u32) -> bool {
    current.is_some_and(|(message_id, state)| {
        message_id == timer_message_id && state == "transport_closed"
    })
}

/// The same for a shell, which also needs the stream to be going on.
pub fn shell_transport_close_pending(
    current: Option<(u32, &str)>,
    stream_status: Status,
    timer_message_id: u32,
) -> bool {
    transport_close_pending(current, timer_message_id) && !stream_status.is_terminal()
}

/// Whether the timer of a provider retry still has something to do: nobody is
/// running the provider, the stream is going on, the retry is still wanted,
/// and nothing waits for the client.
pub fn provider_retry_due(
    provider_active: bool,
    status: Status,
    resume_wanted: bool,
    pending_bridges: usize,
) -> bool {
    !(provider_active || status.is_terminal() || !resume_wanted || pending_bridges > 0)
}
