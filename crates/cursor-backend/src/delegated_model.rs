//! One model call of a delegated worker, sent through the model gateway
//! (the streaming half of Go `runProviderPass`).

use std::cell::Cell;
use std::time::Duration;

use crate::delegated_pass::{FIRST_EVENT_TIMEOUT_SECS, first_event_error};
use crate::delegated_stream::{Accumulator, Effect, Outcome};
use crate::model::send::{Channel, Client, Timeouts};
use crate::model::types::StreamRequest;

/// What a call is sent with.
pub struct Call<'a> {
    pub client: &'a Client,
    pub request: &'a StreamRequest,
    pub channel: &'a Channel,
    pub timeouts: Timeouts,
    pub first_event_timeout: Duration,
}

/// What the call came to: what was gathered even if it failed, and the
/// error text if it did.
pub struct Result {
    pub outcome: Outcome,
    pub error: Option<String>,
    pub got_event: bool,
}

/// Sends `request` and gathers what streams back. `on_effect` is told what
/// the driver is to do for each event (progress marks, deltas for the
/// worker's card, progress lines). The call is given up on if no event comes
/// within `first_event_timeout`; `stopped` says whether the task itself was
/// stopped, which is not reported as silence.
pub async fn run(
    call: &Call<'_>,
    sanitize: &dyn Fn(&str) -> String,
    stopped: &dyn Fn() -> bool,
    on_effect: &mut dyn FnMut(Effect),
) -> Result {
    let got_event = Cell::new(false);
    let mut accumulator = Accumulator::new(sanitize);
    let streaming = call
        .client
        .stream(call.request, call.channel, call.timeouts, |event| {
            got_event.set(true);
            for effect in accumulator.push(&event) {
                on_effect(effect);
            }
        });
    let waited = tokio::select! {
        result = streaming => Some(result),
        () = first_silence(&got_event, call.first_event_timeout) => None,
    };
    let error = match waited {
        Some(Ok(())) => None,
        Some(Err(error)) => Some(first_event_error(
            &error.to_string(),
            got_event.get(),
            false,
            stopped(),
        )),
        None => Some(first_event_error(
            "context canceled",
            false,
            true,
            stopped(),
        )),
    };
    Result {
        outcome: accumulator.finish(),
        error,
        got_event: got_event.get(),
    }
}

/// Finishes once the wait for a first event ran out; never if one came.
async fn first_silence(got_event: &Cell<bool>, wait: Duration) {
    tokio::time::sleep(wait).await;
    if got_event.get() {
        std::future::pending::<()>().await;
    }
}

/// The wait the worker allows for a first event.
pub const FIRST_EVENT_TIMEOUT: Duration = Duration::from_secs(FIRST_EVENT_TIMEOUT_SECS);
