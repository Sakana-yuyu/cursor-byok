//! The two ends of a successful turn (Go `service_turn.go`
//! `completeSuccessfulTurn` and `finishSuccessfulTurnAfterCheckpoint`): what
//! the history is told when it completes, and what the client is told once the
//! checkpoint that carries the completion has been sent.

use serde_json::json;

use crate::broker::{Broker, BrokerError, Event, Phase};
use crate::cancel::metadata_entry;
use crate::events;
use crate::history::HistoryEntry;
use crate::turn::Usage;

/// The history entry that says the turn completed, with the model call it
/// ended on.
pub fn completed_entry(turn_seq: i64, request_id: &str, model_call_id: &str) -> HistoryEntry {
    metadata_entry(
        turn_seq,
        request_id,
        "turn_completed",
        &json!({"model_call_id": model_call_id}),
    )
}

/// After the checkpoint is out: the client is told the turn ended with the
/// usage, the stream completes and its phase is `Completed`. The caller then
/// drains the conversation's run queue.
pub fn finish_after_checkpoint(
    broker: &Broker,
    request_id: &str,
    usage: &Usage,
) -> Result<(), BrokerError> {
    broker.publish(
        request_id,
        Event {
            message: Some(events::turn_ended(
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
            )),
            ..Event::default()
        },
    )?;
    broker.complete(request_id, "", "")?;
    broker.set_phase(request_id, Phase::Completed);
    Ok(())
}
