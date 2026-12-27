//! A client's cancel of a turn, in the order Go does it
//! (`service_intent.go` `handleCancelIntent`). The decisions are `cancel`'s;
//! what touches the world (history, checkpoint, client messages, delegated
//! work) is behind [`Effects`], so the order can be tested without any of it.

use crate::broker::{Broker, Phase};
use crate::cancel::{
    ExecView, control_entry, entry_reason, is_follow_up_reason, plan_exec_cancels, terminal_message,
};
use crate::history::HistoryEntry;

/// The terminal status that makes a cancel an interruption.
pub const CONVERSATION_STATUS_INTERRUPTED: &str = "interrupted";

/// What the client asked.
#[derive(Clone, Debug, Default)]
pub struct CancelIntent {
    pub request_id: String,
    pub reason: String,
    pub terminal_status: String,
}

/// An exec waiting for the client is the bridge's own pending instruction:
/// Go has one `PendingExec` for both the cancel and the result paths.
pub use crate::bridge::PendingExec;

/// What a cancel does to the world.
pub trait Effects {
    /// Takes the request out of the conversation's queue if it waits there.
    /// `None` when it was not queued.
    fn cancel_queued_run(&mut self, intent: &CancelIntent) -> Option<Result<(), String>>;
    /// A follow-up message replaces the turn: delegated work goes on in the background.
    fn background_follow_up_delegations(&mut self);
    /// Any other cancel stops the stream's delegated work.
    fn cancel_stream_delegations(&mut self);
    fn has_checkpoint(&mut self) -> bool;
    fn pending_execs(&mut self) -> Vec<PendingExec>;
    /// Forgets the pending execs, interactions, completion and signals.
    fn clear_pending(&mut self);
    /// Writes the entry to the history; on failure, to the checkpoint in memory.
    fn append_entry(&mut self, entry: HistoryEntry) -> Result<(), String>;
    fn close_pending_interactions(&mut self, reason: &str);
    fn cancel_subagent(&mut self, exec_id: &str, follow_up: bool);
    fn publish_exec_abort(&mut self, exec: &PendingExec);
    fn publish_checkpoint_cancel(&mut self, message: &str) -> Result<(), String>;
    fn flush_checkpoint(&mut self);
    fn publish_turn_ended(&mut self);
    fn drain_run_queue(&mut self);
}

/// Go `handleCancelIntent`.
pub fn handle_cancel(
    broker: &Broker,
    effects: &mut impl Effects,
    intent: &CancelIntent,
) -> Result<(), String> {
    let request_id = intent.request_id.as_str();
    let Some(turn_seq) = broker.with(request_id, |s| s.turn_seq) else {
        if let Some(result) = effects.cancel_queued_run(intent) {
            return result;
        }
        return Err(format!("request is not active: {request_id}"));
    };
    let follow_up = is_follow_up_reason(&intent.reason);
    // The provider is cut off first, before anything slow.
    broker.stop_provider(request_id);
    if follow_up {
        effects.background_follow_up_delegations();
    } else {
        effects.cancel_stream_delegations();
    }
    let has_checkpoint = effects.has_checkpoint();
    let pending = effects.pending_execs();
    if has_checkpoint {
        let interrupted = intent.terminal_status.trim() == CONVERSATION_STATUS_INTERRUPTED;
        let entry = control_entry(turn_seq, request_id, &intent.reason, interrupted);
        effects.append_entry(entry)?;
        effects.close_pending_interactions(entry_reason(&intent.reason));
    }
    let views: Vec<ExecView<'_>> = pending
        .iter()
        .map(|p| ExecView {
            exec_id: &p.exec_id,
            kind: p.kind,
            stream_state: &p.stream_state,
        })
        .collect();
    for cancel in plan_exec_cancels(&views) {
        if cancel.cancel_subagent {
            effects.cancel_subagent(&cancel.exec_id, follow_up);
        }
        if cancel.abort
            && let Some(exec) = pending.iter().find(|p| p.exec_id == cancel.exec_id)
        {
            effects.publish_exec_abort(exec);
        }
    }
    effects.clear_pending();
    let message = terminal_message(&intent.reason);
    if has_checkpoint {
        effects.publish_checkpoint_cancel(message)?;
        effects.flush_checkpoint();
        return Ok(());
    }
    broker.set_phase(request_id, Phase::Canceled);
    effects.publish_turn_ended();
    let result = broker
        .cancel(request_id, message)
        .map_err(|e| e.to_string());
    effects.drain_run_queue();
    result
}
