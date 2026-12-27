//! The part of [`service_cancel::Effects`] that a stream's own actor can do
//! itself: the history file, the pending execs and interactions, and a list
//! of what is to be told to the client and to other parts of the service.
//! What lives elsewhere (delegated work, the checkpoint, the run queue) is
//! left as requests in [`Outbound`] for the code that owns it to carry out.

use crate::broker::{Broker, Event};
use crate::cancel::first_non_empty;
use crate::events;
use crate::history::ConversationFileStore;
use crate::history::HistoryEntry;
use crate::pending::Bridges;
use crate::service_cancel::{CancelIntent, Effects, PendingExec};

/// What a cancel asks others to do, in the order it asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outbound {
    BackgroundFollowUpDelegations,
    CancelStreamDelegations,
    CloseInteractions { reason: String },
    CancelSubagent { exec_id: String, follow_up: bool },
    ExecAbort { exec_id: String, message_id: u32 },
    CheckpointCancel { message: String },
    FlushCheckpoint,
    TurnEnded,
    DrainRunQueue,
}

/// A stream's side of a cancel.
pub struct StreamCancel<'a> {
    pub store: &'a ConversationFileStore,
    pub conversation_id: &'a str,
    pub bridges: &'a mut Bridges<PendingExec, crate::bridge::interaction::PendingInteraction>,
    pub checkpoint_initialized: bool,
    pub outbox: Vec<Outbound>,
}

impl Effects for StreamCancel<'_> {
    fn cancel_queued_run(&mut self, _intent: &CancelIntent) -> Option<Result<(), String>> {
        // The run queue belongs to the dispatcher, which asks it before it
        // hands a cancel to a stream that does not exist.
        None
    }

    fn background_follow_up_delegations(&mut self) {
        self.outbox.push(Outbound::BackgroundFollowUpDelegations);
    }

    fn cancel_stream_delegations(&mut self) {
        self.outbox.push(Outbound::CancelStreamDelegations);
    }

    fn has_checkpoint(&mut self) -> bool {
        self.checkpoint_initialized
    }

    fn pending_execs(&mut self) -> Vec<PendingExec> {
        let mut execs: Vec<PendingExec> = self.bridges.execs.values().cloned().collect();
        execs.sort_by(|a, b| a.exec_id.cmp(&b.exec_id));
        execs
    }

    fn clear_pending(&mut self) {
        self.bridges.take_execs();
        self.bridges.interactions.clear();
    }

    fn append_entry(&mut self, entry: HistoryEntry) -> Result<(), String> {
        self.store
            .append(self.conversation_id, vec![entry])
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn close_pending_interactions(&mut self, reason: &str) {
        let reason = first_non_empty([reason, "user aborted"]).to_owned();
        self.outbox.push(Outbound::CloseInteractions { reason });
    }

    fn cancel_subagent(&mut self, exec_id: &str, follow_up: bool) {
        self.outbox.push(Outbound::CancelSubagent {
            exec_id: exec_id.to_owned(),
            follow_up,
        });
    }

    fn publish_exec_abort(&mut self, exec: &PendingExec) {
        self.outbox.push(Outbound::ExecAbort {
            exec_id: exec.exec_id.clone(),
            message_id: exec.message_id,
        });
    }

    fn publish_checkpoint_cancel(&mut self, message: &str) -> Result<(), String> {
        self.outbox.push(Outbound::CheckpointCancel {
            message: message.to_owned(),
        });
        Ok(())
    }

    fn flush_checkpoint(&mut self) {
        self.outbox.push(Outbound::FlushCheckpoint);
    }

    fn publish_turn_ended(&mut self) {
        self.outbox.push(Outbound::TurnEnded);
    }

    fn drain_run_queue(&mut self) {
        self.outbox.push(Outbound::DrainRunQueue);
    }
}

/// Sends what the broker can send itself — the abort of an exec and the end
/// of the turn — and returns the requests that belong to someone else, in order.
pub fn deliver(broker: &Broker, request_id: &str, outbox: Vec<Outbound>) -> Vec<Outbound> {
    let mut left = Vec::new();
    for request in outbox {
        let message = match &request {
            Outbound::ExecAbort { message_id, .. } => events::exec_abort(*message_id),
            Outbound::TurnEnded => events::turn_ended(0, 0, 0, 0),
            _ => {
                left.push(request);
                continue;
            }
        };
        // A stream that is gone has nobody to tell; Go logs the failure and goes on.
        let _ = broker.publish(
            request_id,
            Event {
                message: Some(message),
                ..Event::default()
            },
        );
    }
    left
}
