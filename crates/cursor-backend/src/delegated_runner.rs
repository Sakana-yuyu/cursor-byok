//! One model call of a delegated worker as the worker loop asks for it: the
//! request is made from the template and what the pass carries, sent through
//! the gateway, and what streams back is reported to a sink (Go
//! `runProviderPass`). The loop is synchronous, so the call is waited for on
//! the runtime the worker runs beside.

use std::time::Duration;

use tokio::runtime::Handle;

use crate::delegated_loop::PassOutcome;
use crate::delegated_model::{Call, run};
use crate::delegated_pass::{PassView, model_call_id, usage_status};
use crate::delegated_stream::Effect;
use crate::model::send::{Channel, Client, Timeouts};
use crate::model::types::{StreamRequest, Usage};

/// Where a pass reports to.
pub trait PassSink {
    /// The worker made progress.
    fn progress(&mut self);
    /// Text for the worker's card in the parent stream.
    fn text_delta(&mut self, model_call_id: &str, text: &str);
    fn thinking_delta(&mut self, model_call_id: &str, text: &str);
    /// A line for the task's progress.
    fn visible_update(&mut self, text: &str);
    /// How the call was recorded once it ended.
    fn usage(&mut self, record: UsageRecord);
    /// Whether the task was stopped.
    fn stopped(&self) -> bool;
    /// The supervisor's cleaning of text for the progress line.
    fn sanitize(&self, text: &str) -> String;
}

/// What is recorded about one model call.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRecord {
    pub model_call_id: String,
    /// `completed` or `provider_error`.
    pub status: &'static str,
    pub usage: Usage,
    pub error_text: String,
}

/// What does not change from one pass to the next.
pub struct Runner<'a> {
    pub handle: &'a Handle,
    pub client: &'a Client,
    pub channel: &'a Channel,
    /// The request with everything but the messages, tools and call id.
    pub template: &'a StreamRequest,
    pub task_id: &'a str,
    pub timeouts: Timeouts,
    pub first_event_timeout: Duration,
}

impl Runner<'_> {
    /// The request one pass sends.
    pub fn request(
        &self,
        view: &PassView,
        tools: &[String],
        provider_pass: usize,
        max_tokens: i64,
        stable_message_count: i64,
    ) -> StreamRequest {
        let mut request = self.template.clone();
        request.model_call_id = model_call_id(self.task_id, provider_pass);
        request.messages = view.messages.clone();
        request.tools = tools.to_vec();
        request.max_tokens = max_tokens;
        request.stable_message_count = stable_message_count;
        request
    }

    /// Runs the pass; the second half is the error text if it failed.
    pub fn run_pass(
        &self,
        sink: &mut dyn PassSink,
        request: &StreamRequest,
    ) -> (PassOutcome, Option<String>) {
        let call_id = request.model_call_id.clone();
        let result = {
            let sink_ref = std::cell::RefCell::new(&mut *sink);
            self.handle.block_on(run(
                &Call {
                    client: self.client,
                    request,
                    channel: self.channel,
                    timeouts: self.timeouts,
                    first_event_timeout: self.first_event_timeout,
                },
                &|text| sink_ref.borrow().sanitize(text),
                &|| sink_ref.borrow().stopped(),
                &mut |effect| {
                    let mut sink = sink_ref.borrow_mut();
                    match effect {
                        Effect::Progress => sink.progress(),
                        Effect::TextDelta(text) => sink.text_delta(&call_id, &text),
                        Effect::ThinkingDelta(text) => sink.thinking_delta(&call_id, &text),
                        Effect::VisibleUpdate(text) => sink.visible_update(&text),
                    }
                },
            ))
        };
        let usage = result.outcome.usage.clone().unwrap_or_default();
        sink.usage(UsageRecord {
            model_call_id: call_id,
            status: usage_status(result.error.is_some()),
            usage,
            error_text: result.error.clone().unwrap_or_default(),
        });
        (
            PassOutcome {
                text: result.outcome.text,
                invocations: result.outcome.invocations,
            },
            result.error,
        )
    }
}
