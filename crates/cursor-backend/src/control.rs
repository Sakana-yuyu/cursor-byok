//! What a turn does next: whether the provider is to be called, or the turn
//! finished, or the stream left waiting (Go `reconcileStream` and its
//! neighbours in `actor.go`).

use std::time::Duration;

use crate::broker::{Phase, Status};
use crate::turn::PendingCompletion;

/// How long a stream whose client is gone is let be before it is looked at.
pub const ORPHAN_SUBSCRIBER_GRACE_PERIOD: Duration = Duration::from_secs(3 * 60);

/// What is asked of the provider next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProviderAction {
    #[default]
    None,
    /// Call it for the turn's first pass.
    Start,
    /// Call it again with what the client answered.
    Resume,
}

impl ProviderAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Start => "start",
            Self::Resume => "resume",
        }
    }
}

/// What the turn is waiting on, as far as deciding goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub status: Status,
    pub provider_active: bool,
    pub pending_execs: usize,
    pub pending_interactions: usize,
    /// A question waits that only the user can answer.
    pub awaiting_user: bool,
    pub compaction_pending: bool,
}

/// What to do about the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing is to be done.
    Nothing,
    /// The turn is now in this phase, and stays there until something comes.
    Phase(Phase),
    /// The provider ended its last pass and everything it asked for is
    /// answered: the turn is over.
    Complete(PendingCompletion),
    /// Call the provider.
    DriveProvider,
}

/// What the provider is to do next, and what it left unfinished.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control {
    pub action: ProviderAction,
    pub completion: Option<PendingCompletion>,
}

impl Control {
    /// Something asks for the provider. A call to start the turn is not
    /// turned into a resume; asking for nothing clears it.
    pub fn request(&mut self, action: ProviderAction) {
        match action {
            ProviderAction::Start => self.action = ProviderAction::Start,
            ProviderAction::Resume => {
                if self.action != ProviderAction::Start {
                    self.action = ProviderAction::Resume;
                }
            }
            ProviderAction::None => self.action = ProviderAction::None,
        }
    }

    /// A provider pass is about to begin: what was asked of it is done.
    pub fn pass_started(&mut self) {
        self.action = ProviderAction::None;
    }

    /// The end of a pass that waits for the client's answers. It is merged
    /// with one that is waiting already.
    pub fn remember_completion(&mut self, completion: PendingCompletion) {
        self.completion = Some(PendingCompletion::merged(
            self.completion.as_ref(),
            completion,
        ));
    }

    /// What the turn is to do now. Only a stream that is going on, whose
    /// provider is not running, and which waits for nothing, goes on.
    pub fn reconcile(&mut self, snapshot: &Snapshot) -> Step {
        if snapshot.status.is_terminal() || snapshot.provider_active {
            return Step::Nothing;
        }
        if snapshot.pending_execs + snapshot.pending_interactions > 0 {
            return Step::Phase(if snapshot.awaiting_user {
                Phase::AwaitingUser
            } else if snapshot.compaction_pending {
                Phase::Compacting
            } else {
                Phase::WaitingExternal
            });
        }
        if snapshot.compaction_pending {
            return Step::Phase(Phase::Compacting);
        }
        let mut action = self.action;
        if let Some(completion) = self.completion.take() {
            if completion.disposition == crate::turn::Disposition::ResumeAfterExternal {
                if self.action != ProviderAction::Start {
                    self.action = ProviderAction::Resume;
                }
                action = ProviderAction::Resume;
            } else {
                return Step::Complete(completion);
            }
        }
        match action {
            ProviderAction::Start | ProviderAction::Resume => Step::DriveProvider,
            ProviderAction::None => Step::Phase(Phase::Idle),
        }
    }
}

/// Whether an answer of the provider is for the call that is running: a token
/// of 0 is for none.
pub fn provider_token_matches(current: u64, token: u64) -> bool {
    token != 0 && current == token
}

/// Whether a stream is done being driven: it ended, or its turn did.
pub fn should_stop(status: Status, phase: Phase) -> bool {
    status.is_terminal() || phase.is_terminal()
}

/// Whether to look again at a stream whose client may have left: not when one
/// is subscribed, or the stream is over.
pub fn maybe_orphaned(subscribers: usize, status: Status) -> bool {
    subscribers == 0 && !status.is_terminal()
}
