//! Where a decoded client message goes: into the queue of its conversation, or
//! to the stream of its request (Go `backend/forwarder`: the dispatch half of
//! `actor.go`, `run_queue.go`, `service_stream_cleanup.go`).
//!
//! Handing the message to what runs the turn is the caller's part: this says
//! which stream, which command, and whether to wait for it.

use std::sync::{Mutex, PoisonError};

use crate::broker::{Broker, Phase, Removed};
use crate::inbound::{Intent, Kind};
use crate::run_queue::{Admission, RunQueue};

/// What the stream's turn is told to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Run,
    Cancel,
    Metadata,
    ExecResult,
    ExecControl,
    InteractionResult,
}

impl Command {
    pub fn of(kind: &Kind) -> Self {
        match kind {
            Kind::Run => Self::Run,
            Kind::Cancel { .. } => Self::Cancel,
            Kind::Metadata | Kind::KvResult(_) => Self::Metadata,
            Kind::ExecResult(_) => Self::ExecResult,
            Kind::ExecControl(_) => Self::ExecControl,
            Kind::InteractionResult(_) => Self::InteractionResult,
        }
    }

    /// Results of tools that run side by side arrive side by side; handing
    /// them over must not wait for the one before.
    pub fn waits(self) -> bool {
        !matches!(self, Self::ExecResult | Self::InteractionResult)
    }
}

/// What became of a message.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// A run that waits for the one that is running.
    Queued { owner: String, position: usize },
    /// A run that is there already.
    Duplicate { owner: String },
    /// A run that may start: its stream is ready for the `run` command.
    Run,
    /// To the stream of the request.
    Deliver(Command),
    /// Nothing to do: the stream is over, or never was and need not be.
    Dropped,
}

#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("{0}")]
    Rejected(String),
    #[error("metadata intent requires active request context: {0}")]
    NoContext(String),
    #[error("request is not active: {0}")]
    NotActive(String),
    #[error(transparent)]
    Broker(#[from] crate::broker::BrokerError),
    /// A run that was let in could not start. The conversation is free again.
    #[error("start admitted run: {0}")]
    Start(Box<DispatchError>),
}

/// The runs waiting behind the one that runs, and the streams they run on.
pub struct Dispatcher {
    broker: Broker,
    queue: RunQueue<Intent>,
    /// Runs that moved up in their queue and are to be started.
    promoted: Mutex<Vec<Intent>>,
}

/// A run cannot change the context size of one that is there already.
fn check_context(existing: &Intent, incoming: &Intent) -> Result<(), DispatchError> {
    let wanted = incoming.model.context_window_tokens;
    if wanted > 0 && existing.model.context_window_tokens != wanted {
        return Err(DispatchError::Rejected(
            "该请求已运行或排队，不能静默切换 Context；请先取消旧请求，或在结束后使用新请求应用上下文档位".into(),
        ));
    }
    Ok(())
}

impl Dispatcher {
    pub fn new(broker: Broker) -> Self {
        Self {
            broker,
            queue: RunQueue::new(),
            promoted: Mutex::default(),
        }
    }

    pub fn queue(&self) -> &RunQueue<Intent> {
        &self.queue
    }

    /// Frees the conversation of a stream that was dropped, if it ran there.
    /// Register it with [`Broker::on_removed`].
    pub fn removed(&self, stream: &Removed) {
        self.finish_turn(&stream.conversation_id, &stream.request_id);
    }

    /// Ends a turn in its conversation. The run that moves up is to be started;
    /// see [`start_promoted`](Self::start_promoted).
    pub fn finish_turn(&self, conversation_id: &str, request_id: &str) {
        if let Some(next) = self.queue.finish(conversation_id, request_id) {
            self.promoted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(next);
        }
    }

    /// Takes in a message.
    pub fn dispatch(&self, intent: &Intent) -> Result<Route, DispatchError> {
        if intent.kind == Kind::Run {
            self.reconcile_stale_owner(&intent.conversation_id);
            return match self.queue.submit_checked(intent, check_context)? {
                Admission::Queued { owner, position } => Ok(Route::Queued { owner, position }),
                Admission::Duplicate { owner } => Ok(Route::Duplicate { owner }),
                Admission::Start => self.start_admitted(intent),
            };
        }
        if !self.stream_for_intent(intent)? {
            return Ok(Route::Dropped);
        }
        Ok(Route::Deliver(Command::of(&intent.kind)))
    }

    /// Starts the runs that moved up in their queues, and those that move up
    /// when one of them cannot start, until there are no more. `started` is told
    /// of each run that can go ahead.
    pub fn start_promoted(&self, mut started: impl FnMut(&Intent)) {
        loop {
            let next =
                std::mem::take(&mut *self.promoted.lock().unwrap_or_else(PoisonError::into_inner));
            if next.is_empty() {
                return;
            }
            for intent in next {
                if self.start_admitted(&intent).is_ok() {
                    started(&intent);
                }
            }
        }
    }

    fn start_admitted(&self, intent: &Intent) -> Result<Route, DispatchError> {
        match self.stream_for_intent(intent) {
            Ok(_) => Ok(Route::Run),
            Err(error) => {
                let request_id = intent.request_id.trim();
                let over = self
                    .broker
                    .with(request_id, |stream| stream.status.is_terminal());
                if over == Some(false) {
                    self.broker.set_phase(request_id, Phase::Failed);
                    // Nobody is told twice: the stream may have ended meanwhile.
                    let _ = self.broker.fail(
                        request_id,
                        "startup_error",
                        "[internal] Run startup failed",
                    );
                }
                self.finish_turn(&intent.conversation_id, &intent.request_id);
                Err(DispatchError::Start(Box::new(error)))
            }
        }
    }

    /// A run that is still waiting is taken out. Whether one was.
    pub fn cancel_queued(&self, intent: &Intent) -> bool {
        let (conversation_id, request_id) =
            (intent.conversation_id.trim(), intent.request_id.trim());
        if conversation_id.is_empty() {
            self.queue.cancel_queued_by_request_id(request_id).is_some()
        } else {
            self.queue
                .cancel_queued(conversation_id, request_id)
                .is_some()
        }
    }

    /// Frees a conversation whose owner has no stream: it was dropped without
    /// anyone telling the queue.
    fn reconcile_stale_owner(&self, conversation_id: &str) {
        let owner = self.queue.owner(conversation_id);
        if !owner.is_empty() && !self.broker.contains(&owner) {
            self.finish_turn(conversation_id, &owner);
        }
    }

    /// Makes ready the stream a message is for. `false` when it has none.
    fn stream_for_intent(&self, intent: &Intent) -> Result<bool, DispatchError> {
        let request_id = intent.request_id.trim();
        match intent.kind {
            Kind::Run => {
                if let Some(over) = self.broker.is_over(request_id)
                    && (intent.force_new_turn || over)
                {
                    self.broker.reopen(request_id);
                    return Ok(true);
                }
                let text = intent
                    .user_message
                    .as_ref()
                    .map_or("", |message| message.text.as_str());
                self.broker.open(crate::broker::Opening {
                    conversation_id: &intent.conversation_id,
                    model_id: &intent.model.model_id,
                    model_name: &intent.model.model_name,
                    mode: intent.mode,
                    latest_user_text: text,
                    ..crate::broker::Opening::new(&intent.request_id)
                })?;
                Ok(true)
            }
            Kind::Metadata | Kind::KvResult(_) => match self.broker.is_over(request_id) {
                None if intent.has_explicit_mode || intent.starts_run => {
                    Err(DispatchError::NoContext(intent.request_id.clone()))
                }
                None | Some(true) => Ok(false),
                Some(false) => Ok(true),
            },
            _ => match self.broker.is_over(request_id) {
                None => Err(DispatchError::NotActive(intent.request_id.clone())),
                Some(over) => Ok(!over),
            },
        }
    }
}
