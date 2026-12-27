//! The requests being served right now: who listens, what was said, how each
//! ended (Go `backend/forwarder`: `broker.go`).
//!
//! Go keeps one big `ActiveStream` per request. Here the broker owns only what
//! it needs to do its work; whatever the turn runtime needs on top lives with
//! the runtime.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use cursor_proto::agent::v1::{AgentMode, AgentServerMessage};
use tokio::sync::mpsc;

use crate::history::ConversationFileStore;
use crate::inbound::{SavedLoop, Selected, Session, Stream as StreamSettings};
use crate::turn::TimerKind;

/// How long a finished stream stays for a client that reconnects.
pub const TERMINAL_RETENTION: Duration = Duration::from_secs(30);

/// The key a stream's staleness watchdog goes by in [`State::timers`].
pub const TURN_STALE_TIMER: &str = "turn_stale";

/// How long a request may have nobody listening before it is taken for
/// abandoned. A client that lost its connection comes back well within this.
pub const ORPHAN_GRACE: Duration = Duration::from_secs(3 * 60);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BrokerError {
    #[error("request_id is required")]
    NoRequestId,
    #[error("unsupported active mode: {0}")]
    UnsupportedMode(String),
    #[error("request is not active: {0}")]
    NotActive(String),
    /// What a cancel finds when the stream is gone.
    #[error("stream is not active: {0}")]
    Gone(String),
    #[error("request has no active subscriber: {0}")]
    NoSubscriber(String),
    #[error("request is terminal: {0}")]
    Terminal(String),
}

impl BrokerError {
    /// A cancel that found nothing to cancel; callers drop it quietly.
    pub fn is_not_active(&self) -> bool {
        matches!(self, Self::Gone(_))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Created,
    Streaming,
    Completed,
    Canceled,
    Failed,
}

impl Status {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Failed)
    }
}

/// Where the turn of a request stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    ProviderRunning,
    WaitingExternal,
    AwaitingUser,
    Compacting,
    Checkpointing,
    Completed,
    Failed,
    Canceled,
}

impl Phase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

/// One thing a client reads off a stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub message: Option<AgentServerMessage>,
    pub end: bool,
    pub error_code: String,
    pub error_message: String,
    pub trace_id: String,
    pub app_error_code: String,
    pub disposition: String,
    pub retry_attempts: u32,
}

/// Why a stream failed, as the client is told.
#[derive(Clone, Debug, Default)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub trace_id: String,
    pub app_error_code: String,
    pub disposition: String,
    pub retry_attempts: i64,
}

/// A stream that was just dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub request_id: String,
    pub conversation_id: String,
    pub turn_seq: i64,
}

/// What a client gets when it starts listening.
pub struct Subscription {
    pub id: String,
    /// Wakes the listener when there is something new to read. One wake-up is
    /// kept while it is busy.
    pub signal: mpsc::Receiver<()>,
    /// Where in the backlog it starts reading.
    pub cursor: usize,
}

/// What a stream is opened with.
#[derive(Clone, Copy, Debug)]
pub struct Opening<'a> {
    pub request_id: &'a str,
    pub conversation_id: &'a str,
    pub turn_seq: i64,
    pub model_id: &'a str,
    pub model_name: &'a str,
    pub mode: AgentMode,
    pub latest_user_text: &'a str,
}

impl<'a> Opening<'a> {
    /// An opening of `request_id` in agent mode, with nothing else said.
    pub fn new(request_id: &'a str) -> Self {
        Self {
            request_id,
            conversation_id: "",
            turn_seq: 0,
            model_id: "",
            model_name: "",
            mode: AgentMode::Agent,
            latest_user_text: "",
        }
    }
}

/// A stream as the broker and its callers see it.
pub struct State {
    pub request_id: String,
    pub conversation_id: String,
    pub turn_seq: i64,
    pub selected: Selected,
    pub mode: AgentMode,
    pub latest_user_text: String,
    pub status: Status,
    pub phase: Phase,
    pub provider_active: bool,
    /// Counts the provider calls the stream has made; an answer from an older
    /// one is not meant for the stream any more.
    pub provider_token: u64,
    /// The same for compactions.
    pub compaction_token: u64,
    /// Stops the provider call; used once, when the stream is canceled.
    pub provider_cancel: Option<Box<dyn FnOnce() + Send>>,
    /// Stops what the stream scheduled, by name.
    pub timers: HashMap<String, Box<dyn FnOnce() + Send>>,
    /// Counts how often each timer was set; a timer that fires with an older
    /// count was replaced or stopped on the way.
    pub timer_tokens: HashMap<String, u64>,
    /// The type of subagent the conversation of the last checkpoint belongs to.
    pub checkpoint_subagent_type: Option<String>,
    pub backlog: Vec<Event>,
    /// Where a listener that joins late starts reading.
    pub backlog_start: usize,
    pub(crate) poll_position: (usize, i64),
    pub(crate) polling: bool,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    subscribers: BTreeMap<String, mpsc::Sender<()>>,
    cleanup: Option<tokio::task::AbortHandle>,
    cleanup_seq: u64,
}

impl State {
    fn new(request_id: String) -> Self {
        let now = SystemTime::now();
        Self {
            request_id,
            conversation_id: String::new(),
            turn_seq: 0,
            selected: Selected::default(),
            mode: AgentMode::Agent,
            latest_user_text: String::new(),
            status: Status::Created,
            phase: Phase::Idle,
            provider_active: false,
            provider_token: 0,
            compaction_token: 0,
            provider_cancel: None,
            timers: HashMap::new(),
            timer_tokens: HashMap::new(),
            checkpoint_subagent_type: None,
            backlog: Vec::with_capacity(64),
            backlog_start: 0,
            poll_position: (0, 0),
            polling: false,
            created_at: now,
            updated_at: now,
            subscribers: BTreeMap::new(),
            cleanup: None,
            cleanup_seq: 0,
        }
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }

    /// Whether the stream is finished, by status or by phase.
    fn is_over(&self) -> bool {
        self.status.is_terminal() || self.phase.is_terminal()
    }

    /// Whether the stream is still running the conversation it names.
    fn is_running(&self, conversation_id: &str) -> bool {
        self.conversation_id.trim() == conversation_id && !self.is_over()
    }

    fn stop_cleanup(&mut self) {
        self.cleanup_seq += 1;
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.abort();
        }
    }

    /// Stops every timer. What was on its way is outdated by it.
    fn stop_timers(&mut self) {
        for (_, stop) in self.timers.drain() {
            stop();
        }
        for token in self.timer_tokens.values_mut() {
            *token += 1;
        }
    }

    /// Stops the timer by this name and forgets how often it was set.
    fn clear_timer(&mut self, key: &str) {
        if let Some(stop) = self.timers.remove(key) {
            stop();
        }
        self.timer_tokens.remove(key);
        self.updated_at = SystemTime::now();
    }

    fn wake_all(&self) {
        for subscriber in self.subscribers.values() {
            // A listener with a wake-up pending does not need another.
            let _ = subscriber.try_send(());
        }
    }
}

type Hook = Arc<dyn Fn(Removed) + Send + Sync>;

struct Shared {
    streams: Mutex<HashMap<String, State>>,
    next_subscriber: Mutex<u64>,
    retention: Duration,
    on_removed: Mutex<Option<Hook>>,
}

/// The registry of live streams. Cloning it gives another handle to the same
/// streams.
#[derive(Clone)]
pub struct Broker {
    shared: Arc<Shared>,
}

impl Default for Broker {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_active(request_id: &str) -> BrokerError {
    BrokerError::NotActive(request_id.trim().to_owned())
}

fn supported(mode: AgentMode) -> Result<AgentMode, BrokerError> {
    match mode {
        AgentMode::Agent
        | AgentMode::Ask
        | AgentMode::Plan
        | AgentMode::Debug
        | AgentMode::Multitask => Ok(mode),
        other => Err(BrokerError::UnsupportedMode(other.as_str_name().to_owned())),
    }
}

impl Broker {
    pub fn new() -> Self {
        Self::with_retention(TERMINAL_RETENTION)
    }

    /// A broker that keeps finished streams for `retention`.
    pub fn with_retention(retention: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                streams: Mutex::default(),
                next_subscriber: Mutex::new(0),
                retention,
                on_removed: Mutex::default(),
            }),
        }
    }

    /// Calls `hook` for each stream that is dropped, after it is gone. Replaces
    /// the hook there was.
    pub fn on_removed(&self, hook: impl Fn(Removed) + Send + Sync + 'static) {
        *lock(&self.shared.on_removed) = Some(Arc::new(hook));
    }

    fn removed(&self, removed: Removed) {
        let hook = lock(&self.shared.on_removed).clone();
        if let Some(hook) = hook {
            hook(removed);
        }
    }

    /// Opens the stream of a request, or refreshes the one there is.
    pub fn open(&self, opening: Opening<'_>) -> Result<(), BrokerError> {
        let request_id = opening.request_id.trim();
        if request_id.is_empty() {
            return Ok(());
        }
        let mode = supported(opening.mode)?;
        let mut streams = lock(&self.shared.streams);
        let stream = streams
            .entry(request_id.to_owned())
            .or_insert_with(|| State::new(request_id.to_owned()));
        stream.conversation_id = opening.conversation_id.trim().to_owned();
        stream.turn_seq = opening.turn_seq;
        stream.selected.model_id = opening.model_id.trim().to_owned();
        stream.selected.model_name = opening.model_name.trim().to_owned();
        stream.mode = mode;
        stream.latest_user_text = opening.latest_user_text.trim().to_owned();
        stream.updated_at = SystemTime::now();
        Ok(())
    }

    /// Looks at a stream, or changes it. `None` if there is none.
    pub fn with<T>(&self, request_id: &str, work: impl FnOnce(&mut State) -> T) -> Option<T> {
        let mut streams = lock(&self.shared.streams);
        streams.get_mut(request_id.trim()).map(work)
    }

    /// Has `spec` run out on the stream after its delay, unless it is replaced
    /// or stopped first. `on_fire` is told what ran out; whether it still
    /// matters is [`Broker::timer_matches`]. A stream that is not there gets
    /// nothing.
    pub fn schedule_timer(
        &self,
        request_id: &str,
        spec: TimerSpec<'_>,
        on_fire: impl FnOnce(TimerEvent) + Send + 'static,
    ) {
        if spec.key.trim().is_empty() {
            return;
        }
        let key = spec.key.to_owned();
        let broker = self.clone();
        let id = request_id.trim().to_owned();
        self.with(request_id, |stream| {
            if let Some(previous) = stream.timers.remove(&key) {
                previous();
            }
            let token = stream.timer_tokens.entry(key.clone()).or_insert(0);
            *token += 1;
            let event = TimerEvent {
                key: key.clone(),
                kind: spec.kind,
                token: *token,
                exec_id: spec.exec_id.trim().to_owned(),
                message_id: spec.message_id,
                reason: spec.reason.trim().to_owned(),
            };
            let handle = {
                let key = key.clone();
                spawn_after(spec.delay, move || {
                    let current = broker.with(&id, |stream| stream.timer_tokens.get(&key).copied());
                    if current.flatten() == Some(event.token) {
                        on_fire(event);
                    }
                })
            };
            stream.timers.insert(
                key,
                Box::new(move || {
                    if let Some(handle) = handle {
                        handle.abort();
                    }
                }),
            );
            stream.updated_at = SystemTime::now();
        });
    }

    /// Whether a timer that ran out is still the one the stream set last.
    pub fn timer_matches(&self, request_id: &str, event: &TimerEvent) -> bool {
        !event.key.trim().is_empty()
            && self
                .with(request_id, |stream| {
                    stream.timer_tokens.get(&event.key).copied().unwrap_or(0) == event.token
                })
                .unwrap_or(false)
    }

    /// Stops the timer by this name.
    pub fn clear_timer(&self, request_id: &str, key: &str) {
        if !key.trim().is_empty() {
            self.with(request_id, |stream| stream.clear_timer(key));
        }
    }

    /// Stops all the timers of the stream.
    pub fn stop_timers(&self, request_id: &str) {
        self.with(request_id, State::stop_timers);
    }

    /// Whether the stream is finished, by status or by phase. `None` if there
    /// is none.
    pub fn is_over(&self, request_id: &str) -> Option<bool> {
        self.with(request_id, |stream| stream.is_over())
    }

    /// Moves a stream to `phase`. Leaving the wait for the client's answer also
    /// drops the watchdog that waits on it.
    pub fn set_phase(&self, request_id: &str, phase: Phase) {
        self.with(request_id, |stream| {
            stream.phase = phase;
            stream.updated_at = SystemTime::now();
            if phase != Phase::WaitingExternal {
                stream.clear_timer(TURN_STALE_TIMER);
            }
        });
    }

    /// Stops the provider pass and the compaction a stream is running: the
    /// call to the provider is cancelled and what they report afterwards is
    /// told apart from the next ones by their tokens. Returns whether there was
    /// a stream.
    pub fn stop_provider(&self, request_id: &str) -> bool {
        self.with(request_id, |stream| {
            if let Some(cancel) = stream.provider_cancel.take() {
                cancel();
            }
            stream.provider_active = false;
            stream.provider_token += 1;
            stream.compaction_token += 1;
        })
        .is_some()
    }

    /// Gets a finished stream ready for the next turn of its request: whatever
    /// it was doing is stopped, listeners that join late start after what was
    /// said. Returns whether it was finished. The caller makes sure nothing is
    /// still working on the old turn.
    pub fn reopen(&self, request_id: &str) -> bool {
        self.with(request_id, |stream| {
            if !stream.is_over() {
                return false;
            }
            if let Some(cancel) = stream.provider_cancel.take() {
                cancel();
            }
            stream.stop_timers();
            stream.stop_cleanup();
            stream.provider_active = false;
            stream.provider_token += 1;
            stream.compaction_token += 1;
            stream.status = Status::Created;
            stream.phase = Phase::Idle;
            stream.backlog_start = stream.backlog.len();
            stream.updated_at = SystemTime::now();
            true
        })
        .unwrap_or(false)
    }

    pub fn contains(&self, request_id: &str) -> bool {
        lock(&self.shared.streams).contains_key(request_id.trim())
    }

    /// Starts a listener. A client may start listening before it has said
    /// anything; the request then gets an empty stream to be filled in later.
    pub fn subscribe(&self, request_id: &str) -> Result<Subscription, BrokerError> {
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return Err(BrokerError::NoRequestId);
        }
        let id = {
            let mut next = lock(&self.shared.next_subscriber);
            *next += 1;
            format!("sub-{next}")
        };
        let (sender, signal) = mpsc::channel(1);
        let mut streams = lock(&self.shared.streams);
        let stream = streams
            .entry(request_id.to_owned())
            .or_insert_with(|| State::new(request_id.to_owned()));
        stream.stop_cleanup();
        stream.subscribers.insert(id.clone(), sender);
        let cursor = if stream.backlog_start > stream.backlog.len() {
            0
        } else {
            stream.backlog_start
        };
        stream.updated_at = SystemTime::now();
        Ok(Subscription { id, signal, cursor })
    }

    /// Stops a listener. Returns how many are left.
    pub fn unsubscribe(&self, request_id: &str, subscriber: &str) -> usize {
        let mut streams = lock(&self.shared.streams);
        let Some(stream) = streams.get_mut(request_id.trim()) else {
            return 0;
        };
        stream.subscribers.remove(subscriber.trim());
        if stream.subscribers.is_empty() {
            self.schedule_cleanup(stream);
        }
        stream.subscribers.len()
    }

    /// Requests other than `keep` that still run `conversation_id`.
    pub fn other_requests(&self, conversation_id: &str, keep: &str) -> Vec<String> {
        let (conversation_id, keep) = (conversation_id.trim(), keep.trim());
        if conversation_id.is_empty() {
            return Vec::new();
        }
        let streams = lock(&self.shared.streams);
        streams
            .iter()
            .filter(|(id, stream)| id.trim() != keep && stream.is_running(conversation_id))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Requests that have not finished, for closing them before shutdown.
    pub fn active_requests(&self) -> Vec<String> {
        let streams = lock(&self.shared.streams);
        streams
            .iter()
            .filter(|(_, stream)| !stream.is_over())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Arms the timer that drops a finished stream nobody listens to.
    fn schedule_cleanup(&self, stream: &mut State) {
        if !stream.subscribers.is_empty() || !stream.status.is_terminal() {
            stream.stop_cleanup();
            return;
        }
        stream.stop_cleanup();
        let sequence = stream.cleanup_seq;
        let request_id = stream.request_id.clone();
        let broker = self.clone();
        let retention = self.shared.retention;
        stream.cleanup = spawn_after(retention, move || {
            broker.cleanup(&request_id, sequence);
        });
        stream.updated_at = SystemTime::now();
    }

    fn cleanup(&self, request_id: &str, sequence: u64) {
        let removed = {
            let mut streams = lock(&self.shared.streams);
            let Some(stream) = streams.get_mut(request_id) else {
                return;
            };
            if stream.cleanup_seq != sequence {
                return;
            }
            let removed = removal(stream);
            streams.remove(request_id);
            removed
        };
        self.removed(removed);
    }

    /// Drops the placeholder of a request that never came to anything. A
    /// finished stream is left to its timer.
    pub fn remove_if_idle(&self, request_id: &str) -> bool {
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return false;
        }
        let removed = {
            let mut streams = lock(&self.shared.streams);
            let Some(stream) = streams.get(request_id) else {
                return false;
            };
            if !stream.subscribers.is_empty()
                || stream.status.is_terminal()
                || stream.provider_active
                || !stream.backlog.is_empty()
                || !stream.conversation_id.trim().is_empty()
            {
                return false;
            }
            let removed = removal(stream);
            streams.remove(request_id);
            removed
        };
        self.removed(removed);
        true
    }

    /// Adds an event for the listeners to read. Nothing is added to a finished
    /// stream, except its end.
    pub fn publish(&self, request_id: &str, event: Event) -> Result<(), BrokerError> {
        let mut streams = lock(&self.shared.streams);
        let stream = streams
            .get_mut(request_id.trim())
            .ok_or_else(|| not_active(request_id))?;
        if !event.end && stream.status.is_terminal() {
            return Ok(());
        }
        stream.backlog.push(event);
        stream.updated_at = SystemTime::now();
        stream.wake_all();
        Ok(())
    }

    /// Like [`publish`](Self::publish), but only if someone is listening: an
    /// exec request put where nobody reads it would be taken for sent.
    pub fn publish_to_listener(&self, request_id: &str, event: Event) -> Result<(), BrokerError> {
        let request_id = request_id.trim();
        let mut streams = lock(&self.shared.streams);
        let stream = streams
            .get_mut(request_id)
            .ok_or_else(|| not_active(request_id))?;
        if stream.status.is_terminal() || stream.subscribers.is_empty() {
            return Err(BrokerError::NoSubscriber(request_id.to_owned()));
        }
        if stream.phase.is_terminal() {
            return Err(BrokerError::Terminal(request_id.to_owned()));
        }
        stream.backlog.push(event);
        stream.updated_at = SystemTime::now();
        stream.wake_all();
        Ok(())
    }

    /// The events from `cursor` on.
    pub fn read(&self, request_id: &str, cursor: usize) -> Result<Vec<Event>, BrokerError> {
        let streams = lock(&self.shared.streams);
        let stream = streams
            .get(request_id.trim())
            .ok_or_else(|| not_active(request_id))?;
        Ok(stream.backlog.get(cursor..).unwrap_or_default().to_vec())
    }

    /// Ends a stream that is not over; one that is gets nothing more.
    fn end(
        &self,
        request_id: &str,
        status: Status,
        missing: fn(&str) -> BrokerError,
        event: Event,
    ) -> Result<(), BrokerError> {
        let request_id = request_id.trim();
        let mut streams = lock(&self.shared.streams);
        let stream = streams
            .get_mut(request_id)
            .ok_or_else(|| missing(request_id))?;
        if stream.status.is_terminal() {
            return Ok(());
        }
        stream.stop_timers();
        if status == Status::Canceled {
            if let Some(cancel) = stream.provider_cancel.take() {
                cancel();
            }
            stream.provider_active = false;
        }
        stream.status = status;
        stream.updated_at = SystemTime::now();
        let unheard = stream.subscribers.is_empty();
        stream.backlog.push(event);
        stream.wake_all();
        if unheard {
            self.schedule_cleanup(stream);
        }
        Ok(())
    }

    /// Ends a stream well.
    pub fn complete(&self, request_id: &str, code: &str, message: &str) -> Result<(), BrokerError> {
        self.end(
            request_id,
            Status::Completed,
            not_active,
            Event {
                end: true,
                error_code: code.trim().to_owned(),
                error_message: message.trim().to_owned(),
                ..Event::default()
            },
        )
    }

    /// Ends a stream with an error.
    pub fn fail(&self, request_id: &str, code: &str, message: &str) -> Result<(), BrokerError> {
        self.fail_with(
            request_id,
            Failure {
                code: code.into(),
                message: message.into(),
                ..Failure::default()
            },
        )
    }

    /// Ends a stream with an error, and what the client may want to know of it.
    pub fn fail_with(&self, request_id: &str, failure: Failure) -> Result<(), BrokerError> {
        self.end(
            request_id,
            Status::Failed,
            not_active,
            Event {
                end: true,
                error_code: failure.code.trim().to_owned(),
                error_message: failure.message.trim().to_owned(),
                trace_id: failure.trace_id.trim().to_owned(),
                app_error_code: failure.app_error_code.trim().to_owned(),
                disposition: failure.disposition.trim().to_owned(),
                retry_attempts: u32::try_from(failure.retry_attempts.max(0)).unwrap_or(u32::MAX),
                ..Event::default()
            },
        )
    }

    /// Stops a stream, and the provider call it was making.
    pub fn cancel(&self, request_id: &str, message: &str) -> Result<(), BrokerError> {
        let message = match message.trim() {
            "" => "[canceled] User aborted request",
            message => message,
        };
        self.end(
            request_id,
            Status::Canceled,
            |id| BrokerError::Gone(id.to_owned()),
            Event {
                end: true,
                error_code: "canceled".into(),
                error_message: message.to_owned(),
                ..Event::default()
            },
        )
    }
}

fn removal(stream: &State) -> Removed {
    Removed {
        request_id: stream.request_id.trim().to_owned(),
        conversation_id: stream.conversation_id.trim().to_owned(),
        turn_seq: stream.turn_seq,
    }
}

/// What a timer is set for.
#[derive(Clone, Copy, Debug)]
pub struct TimerSpec<'a> {
    /// The name it is kept under; see [`TimerKind::key`].
    pub key: &'a str,
    pub delay: Duration,
    pub kind: TimerKind,
    pub exec_id: &'a str,
    pub message_id: u32,
    pub reason: &'a str,
}

/// A timer that ran out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimerEvent {
    pub key: String,
    pub kind: TimerKind,
    /// How often the timer by this name had been set when this one was.
    pub token: u64,
    pub exec_id: String,
    pub message_id: u32,
    pub reason: String,
}

/// Runs `work` after `delay`: on the runtime the caller is in, or, if there is
/// none, on a thread of its own. Only the first can be called off.
fn spawn_after(
    delay: Duration,
    work: impl FnOnce() + Send + 'static,
) -> Option<tokio::task::AbortHandle> {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => Some(
            runtime
                .spawn(async move {
                    tokio::time::sleep(delay).await;
                    work();
                })
                .abort_handle(),
        ),
        Err(_) => {
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                work();
            });
            None
        }
    }
}

/// What decoding a client message needs to know, answered from the live
/// streams and the stored conversations.
pub struct LiveSession<'a, C: Fn(&str) -> Option<String>> {
    pub broker: &'a Broker,
    pub store: &'a ConversationFileStore,
    /// What the channel serving a model is called.
    pub channel_name: C,
}

impl<C: Fn(&str) -> Option<String>> Session for LiveSession<'_, C> {
    fn stream(&self, request_id: &str) -> Option<StreamSettings> {
        self.broker.with(request_id, |stream| StreamSettings {
            conversation_id: stream.conversation_id.trim().to_owned(),
            model: Selected {
                thinking_effort: stream.selected.thinking_effort.trim().to_owned(),
                ..stream.selected.clone()
            },
            mode: stream.mode,
            subagent_type_name: stream
                .checkpoint_subagent_type
                .as_ref()
                .map(|name| name.trim().to_owned()),
        })
    }

    fn has_active_conversation(&self, conversation_id: &str, request_id: &str) -> bool {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            return false;
        }
        if !self
            .broker
            .other_requests(conversation_id, request_id)
            .is_empty()
        {
            return true;
        }
        self.broker
            .with(request_id, |stream| stream.is_running(conversation_id))
            .unwrap_or(false)
    }

    fn saved_loop(&self, conversation_id: &str) -> Option<SavedLoop> {
        let conversation = self.store.load(conversation_id.trim()).ok()??;
        Some(SavedLoop {
            status: conversation.current_loop_status,
            current_request_id: conversation.current_request_id,
        })
    }

    fn channel_model_name(&self, model_id: &str) -> Option<String> {
        (self.channel_name)(model_id.trim())
    }
}
