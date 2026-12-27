//! The supervisor coordinator (Go `SupervisorCoordinator`): the registry of
//! live supervised aggregates and the concurrent shell that drives them.
//!
//! Each aggregate is a tokio task running an event loop over the synchronous
//! state machine in [`crate::supervisor_aggregate`]; worker snapshots reach it
//! through per-attempt watcher tasks, review verdicts through per-review
//! tasks, and the finished payload is delivered to the parent stream. The
//! outside world the shell cannot invent — how reviews are executed and how
//! the parent stream answers — sits behind the [`Reviewer`] and [`StreamOps`]
//! traits.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::{mpsc, watch};

use crate::delegation_runtime::RuntimeConfig;
use crate::delegation_scheduler::Scheduler;
use crate::loop_detector::DEFAULT_CHECKPOINT_INTERVAL;
use crate::supervisor_aggregate::{
    Aggregate, Event, EventKind, Identity, Result as WorkerOutput, ReviewJob, RuntimeState, Snap,
    WorkerRequest, degraded_decision,
};
use crate::supervisor_decision::Decision;

/// How a review pass ends: either the model's decoded verdict or the error
/// the attempt died with. Cancellation never reaches here — a canceled review
/// posts `ReviewAbandoned` instead.
pub type ReviewOutcome = std::result::Result<Decision, String>;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Executes supervision reviews (Go `supervisorProviderAdapter`). The
/// production implementation streams the review model; tests script it.
pub trait Reviewer: Send + Sync {
    fn review<'a>(&'a self, job: ReviewJob) -> BoxFuture<'a, ReviewOutcome>;
}

/// The parent stream as the coordinator needs it (Go's `ActiveStream` reads
/// plus `postStreamCommandAsync`/`failStreamIfNonTerminal`).
pub trait StreamOps: Send + Sync {
    /// Go `supervisedParentExecStillCurrent`: the aggregate's exec is still a
    /// pending `delegation_aggregate` in a live pass of its stream.
    fn parent_exec_current(&self, exec_id: &str) -> bool;
    /// Go `finish`'s post of the delegation result command.
    fn deliver(
        &self,
        aggregate_id: &str,
        exec_id: &str,
        tool_call_id: &str,
        provider_pass: i64,
        payload: String,
    ) -> std::result::Result<(), String>;
    /// Go `failStreamIfNonTerminal` after a failed delivery.
    fn fail_stream(&self, error: &str);
}

/// The exec the aggregate answers (Go's `runtimecore.PendingExec` slice the
/// coordinator reads).
#[derive(Clone, Debug, Default)]
pub struct ExecRef {
    pub exec_id: String,
    pub tool_call_id: String,
    pub provider_pass: i64,
}

struct AggregateHandle {
    cancel: watch::Sender<bool>,
    control: mpsc::Sender<Control>,
}

/// A synchronous question the event loop answers for the registry (Go reads
/// the aggregate under its mutex; here the loop owns the state, so the answer
/// rides back on a oneshot).
enum Control {
    CancelTask {
        task_id: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
}

/// The coordinator: one registry, one scheduler, one reviewer. Cloneable —
/// every clone shares the same inner state.
#[derive(Clone)]
pub struct Coordinator {
    inner: Arc<Inner>,
}

struct Inner {
    scheduler: Scheduler<WorkerRequest>,
    reviewer: Arc<dyn Reviewer>,
    aggregates: Mutex<HashMap<String, AggregateHandle>>,
    runtime_states: Mutex<HashMap<String, RuntimeState>>,
    closed: Mutex<bool>,
}

impl Coordinator {
    pub fn new(scheduler: Scheduler<WorkerRequest>, reviewer: Arc<dyn Reviewer>) -> Self {
        Coordinator {
            inner: Arc::new(Inner {
                scheduler,
                reviewer,
                aggregates: Mutex::new(HashMap::new()),
                runtime_states: Mutex::new(HashMap::new()),
                closed: Mutex::new(false),
            }),
        }
    }

    fn aggregates(&self) -> std::sync::MutexGuard<'_, HashMap<String, AggregateHandle>> {
        self.inner
            .aggregates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Go `rememberRuntimeState`.
    pub fn remember_runtime_state(&self, task_id: &str, state: RuntimeState) {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return;
        }
        self.inner
            .runtime_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id.to_owned(), state);
    }

    /// Go `forgetRuntimeState`.
    pub fn forget_runtime_state(&self, task_id: &str) {
        self.inner
            .runtime_states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id.trim());
    }

    /// Go `runtimeTaskStates`: the remembered states of the named tasks.
    /// The read is the retention pass (Go `runtimeTaskStates`): states of
    /// tasks the caller no longer tracks are dropped, so the map cannot grow
    /// stale entries forever.
    pub fn runtime_task_states(&self, task_ids: &[String]) -> HashMap<String, RuntimeState> {
        let mut states = self
            .inner
            .runtime_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let wanted: std::collections::HashSet<&str> = task_ids.iter().map(|id| id.trim()).collect();
        let mut result = HashMap::new();
        states.retain(|task_id, state| {
            if wanted.contains(task_id.as_str()) {
                result.insert(task_id.clone(), state.clone());
                true
            } else {
                false
            }
        });
        result
    }

    /// Go `Start`: register the aggregate and set its event loop and initial
    /// dispatch going. The parent exec must still be current — a startup
    /// racing the provider loop is rejected before any worker is submitted.
    pub fn start(
        &self,
        stream: Arc<dyn StreamOps>,
        pending: ExecRef,
        base: WorkerRequest,
        workers: Vec<WorkerRequest>,
        config: RuntimeConfig,
    ) -> std::result::Result<String, String> {
        let aggregate_id = pending.exec_id.trim().to_owned();
        if aggregate_id.is_empty() {
            return Err("delegation aggregate exec id is required".into());
        }
        if !stream.parent_exec_current(&aggregate_id) {
            return Err(format!(
                "delegation aggregate startup canceled for provider pass {}",
                pending.provider_pass
            ));
        }
        let worker_count = workers.len();
        let aggregate = Aggregate::new(&aggregate_id, base, workers, config, pending.provider_pass);
        let (events, receiver) = mpsc::channel(16.max(worker_count * 4));
        let (control, control_receiver) = mpsc::channel(8);
        let (cancel, _) = watch::channel(false);
        {
            let mut aggregates = self.aggregates();
            if *self.inner.closed.lock().unwrap_or_else(|e| e.into_inner()) {
                return Err("supervisor coordinator is closed".into());
            }
            if !stream.parent_exec_current(&aggregate_id) {
                return Err(format!(
                    "delegation aggregate startup canceled for provider pass {}",
                    pending.provider_pass
                ));
            }
            if aggregates.contains_key(&aggregate_id) {
                return Err(format!(
                    "supervised aggregate {aggregate_id:?} already exists"
                ));
            }
            aggregates.insert(
                aggregate_id.clone(),
                AggregateHandle {
                    cancel: cancel.clone(),
                    control: control.clone(),
                },
            );
        }
        let result_id = pending.exec_id.trim().to_owned();
        let coordinator = self.clone();
        tokio::spawn(async move {
            run_aggregate(
                coordinator,
                aggregate_id,
                aggregate,
                stream,
                pending,
                receiver,
                control_receiver,
                cancel,
                events,
            )
            .await;
        });
        Ok(result_id)
    }

    /// Go `Cancel`: stop the whole aggregate, if it is still registered.
    pub fn cancel(&self, aggregate_id: &str) {
        let aggregates = self.aggregates();
        if let Some(handle) = aggregates.get(aggregate_id.trim()) {
            let _ = handle.cancel.send(true);
        }
    }

    /// Go `CancelTask`: cancel the one task attempt by any of its ids. Each
    /// aggregate answers for its own state — Go reads it under the mutex;
    /// here the question travels to the loop owning it and the answer rides
    /// back on a oneshot, so the bool is exact, not just "delivered".
    pub async fn cancel_task(&self, task_id: &str) -> bool {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return false;
        }
        let controls: Vec<mpsc::Sender<Control>> = self
            .aggregates()
            .values()
            .map(|handle| handle.control.clone())
            .collect();
        for control in controls {
            let (reply, answer) = tokio::sync::oneshot::channel();
            if control
                .send(Control::CancelTask {
                    task_id: task_id.to_owned(),
                    reply,
                })
                .await
                .is_err()
            {
                continue;
            }
            if answer.await.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// Go `Close`: cancel everything and accept nothing new.
    pub fn close(&self) {
        let handles: Vec<AggregateHandle> = {
            let mut closed = self.inner.closed.lock().unwrap_or_else(|e| e.into_inner());
            if *closed {
                return;
            }
            *closed = true;
            let mut aggregates = self.aggregates();
            aggregates.drain().map(|(_, handle)| handle).collect()
        };
        for handle in &handles {
            let _ = handle.cancel.send(true);
        }
    }

    /// Go `ActiveCount`.
    pub fn active_count(&self) -> usize {
        self.aggregates().len()
    }

    fn remove_aggregate(&self, aggregate_id: &str, handle_identity: &watch::Sender<bool>) {
        let mut aggregates = self.aggregates();
        if aggregates
            .get(aggregate_id)
            .is_some_and(|handle| handle.cancel.same_channel(handle_identity))
        {
            aggregates.remove(aggregate_id);
        }
    }
}

/// The aggregate's slice of the outside world, implementing the state
/// machine's `Effects` by talking to the scheduler, spawning watchers and
/// reviews, and answering the stream.
struct Bridge {
    coordinator: Coordinator,
    stream: Arc<dyn StreamOps>,
    pending: ExecRef,
    events: mpsc::Sender<Event>,
    cancel: watch::Sender<bool>,
    strict: bool,
}

impl crate::supervisor_aggregate::Effects for Bridge {
    fn parent_current(&mut self) -> bool {
        self.stream.parent_exec_current(&self.pending.exec_id)
    }

    fn submit(&mut self, request: &WorkerRequest) -> std::result::Result<(), String> {
        self.coordinator
            .inner
            .scheduler
            .submit(worker_request_to_scheduler(request))
            .map(|_| ())
    }

    fn start_wait(&mut self, identity: &Identity, checkpoint_interval: Duration) {
        let scheduler = self.coordinator.inner.scheduler.clone();
        let events = self.events.clone();
        let cancel = self.cancel.subscribe();
        let identity = identity.clone();
        tokio::spawn(async move {
            watch_attempt(scheduler, identity, checkpoint_interval, events, cancel).await;
        });
    }

    fn start_review(
        &mut self,
        job: ReviewJob,
    ) -> Option<crate::supervisor_aggregate::CancelReview> {
        let reviewer = self.coordinator.inner.reviewer.clone();
        let events = self.events.clone();
        let stream = self.stream.clone();
        let aggregate_cancel = self.cancel.subscribe();
        let strict = self.strict;
        let pending = self.pending.clone();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        tokio::spawn(async move {
            run_review(
                reviewer,
                job,
                stream,
                pending,
                strict,
                events,
                aggregate_cancel,
                cancel_rx,
            )
            .await;
        });
        Some(Box::new(move || {
            let _ = cancel_tx.send(true);
        }))
    }

    fn snapshot(&mut self, task_id: &str) -> Option<Snap> {
        self.coordinator
            .inner
            .scheduler
            .snapshot(task_id)
            .map(|snapshot| scheduler_snapshot_to_snap(&snapshot))
    }

    fn result(&mut self, task_id: &str) -> Option<WorkerOutput> {
        self.coordinator
            .inner
            .scheduler
            .result(task_id)
            .map(|result| WorkerOutput {
                output: result.output,
                error: result.error.unwrap_or_default(),
                metadata: Default::default(),
                tool_call_count: result.tool_call_count,
            })
    }

    fn cancel_if_active(&mut self, task_id: &str) {
        self.coordinator.inner.scheduler.cancel_if_active(task_id);
    }

    fn remember_runtime_state(&mut self, task_id: &str, state: RuntimeState) {
        self.coordinator.remember_runtime_state(task_id, state);
    }

    fn forget_runtime_state(&mut self, task_id: &str) {
        self.coordinator.forget_runtime_state(task_id);
    }

    fn deliver(&mut self, payload: &str) -> std::result::Result<(), String> {
        self.stream.deliver(
            &self.pending.exec_id,
            &self.pending.exec_id,
            &self.pending.tool_call_id,
            self.pending.provider_pass,
            payload.to_owned(),
        )
    }

    fn fail_stream(&mut self, error: &str) {
        self.stream.fail_stream(error);
    }
}

/// The event loop of one aggregate (Go `supervisedAggregate.run` plus its
/// `dispatchInitialWorkers`): the initial submissions first — events cannot
/// arrive before the waiters they spawn exist — then events until the batch
/// completes or dies.
#[allow(clippy::too_many_arguments)]
async fn run_aggregate(
    coordinator: Coordinator,
    aggregate_id: String,
    mut aggregate: Aggregate,
    stream: Arc<dyn StreamOps>,
    pending: ExecRef,
    mut events: mpsc::Receiver<Event>,
    mut control_rx: mpsc::Receiver<Control>,
    cancel: watch::Sender<bool>,
    events_tx: mpsc::Sender<Event>,
) {
    let strict = aggregate.config.strict_unavailable;
    let mut bridge = Bridge {
        coordinator: coordinator.clone(),
        stream,
        pending,
        events: events_tx,
        cancel: cancel.clone(),
        strict,
    };
    let mut cancellation = cancel.subscribe();
    if *cancellation.borrow() {
        aggregate.cancel_tasks(&mut bridge);
    } else {
        aggregate.dispatch_initial_workers(&mut bridge);
    }
    loop {
        if *cancellation.borrow() {
            aggregate.cancel_tasks(&mut bridge);
            break;
        }
        if aggregate.all_tasks_completed() {
            aggregate.finish(&mut bridge);
            break;
        }
        tokio::select! {
            changed = cancellation.changed() => {
                if changed.is_ok() {
                    aggregate.cancel_tasks(&mut bridge);
                }
                break;
            }
            control = control_rx.recv() => {
                let Some(control) = control else { break };
                match control {
                    Control::CancelTask { task_id, reply } => {
                        let _ = reply.send(aggregate.cancel_task(&mut bridge, &task_id));
                    }
                }
            }
            event = events.recv() => {
                let Some(event) = event else { break };
                if event.kind == Some(EventKind::TaskCanceled) {
                    let task_id = event.identity.task_id.clone();
                    aggregate.cancel_task(&mut bridge, &task_id);
                    continue;
                }
                aggregate.handle_event(&mut bridge, event);
            }
        }
    }
    coordinator.remove_aggregate(&aggregate_id, &cancel);
}

/// One attempt's snapshot watcher (Go `startWait`): long-polls the scheduler
/// a checkpoint-interval at a time; a quiet interval makes the snapshot a
/// heartbeat, a terminal one ends the watch.
async fn watch_attempt(
    scheduler: Scheduler<WorkerRequest>,
    identity: Identity,
    checkpoint_interval: Duration,
    events: mpsc::Sender<Event>,
    mut cancel: watch::Receiver<bool>,
) {
    let interval = if checkpoint_interval.is_zero() {
        DEFAULT_CHECKPOINT_INTERVAL
    } else {
        checkpoint_interval
    };
    let mut last_sequence = 0_u64;
    loop {
        if *cancel.borrow() {
            return;
        }
        let after_sequence = last_sequence;
        let mut heartbeat = false;
        // Go's wait context derives from the aggregate's own: cancellation
        // interrupts the long poll immediately, not just at its end.
        let waited = tokio::select! {
            _ = cancel.changed() => return,
            waited = tokio::time::timeout(
                interval,
                scheduler.wait_for_task_update(&identity.task_id, after_sequence),
            ) => waited,
        };
        let snapshot = match waited {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) => {
                if *cancel.borrow() {
                    return;
                }
                post(
                    &events,
                    Event {
                        kind: Some(EventKind::WorkerTerminal),
                        identity: identity.clone(),
                        error,
                        ..Default::default()
                    },
                )
                .await;
                return;
            }
            Err(_) => {
                // The interval elapsed: report what the scheduler last knew,
                // flagged as a heartbeat when nothing moved at all.
                match scheduler.snapshot(&identity.task_id) {
                    Some(snapshot) => {
                        heartbeat = snapshot.sequence <= after_sequence;
                        snapshot
                    }
                    None => {
                        post(
                            &events,
                            Event {
                                kind: Some(EventKind::WorkerTerminal),
                                identity: identity.clone(),
                                error: format!(
                                    "supervised task snapshot {:?} disappeared",
                                    identity.task_id
                                ),
                                ..Default::default()
                            },
                        )
                        .await;
                        return;
                    }
                }
            }
        };
        if snapshot.sequence > last_sequence {
            last_sequence = snapshot.sequence;
        }
        let terminal = crate::supervisor_helpers::delegated_status_terminal(snapshot.status.name());
        if terminal {
            let result = scheduler
                .result(&identity.task_id)
                .map(|result| WorkerOutput {
                    output: result.output,
                    error: result.error.unwrap_or_default(),
                    metadata: Default::default(),
                    tool_call_count: result.tool_call_count,
                })
                .unwrap_or_default();
            post(
                &events,
                Event {
                    kind: Some(EventKind::WorkerTerminal),
                    identity: identity.clone(),
                    snapshot: scheduler_snapshot_to_snap(&snapshot),
                    result,
                    ..Default::default()
                },
            )
            .await;
            return;
        }
        if snapshot.checkpoint.is_some() {
            post(
                &events,
                Event {
                    kind: Some(EventKind::WorkerCheckpoint),
                    identity: identity.clone(),
                    snapshot: scheduler_snapshot_to_snap(&snapshot),
                    heartbeat,
                    ..Default::default()
                },
            )
            .await;
        }
    }
}

/// One review pass (Go `reviewTask`): the verdict — degraded when the review
/// channel itself fails — becomes a `ReviewResult`; cancellation or a parent
/// that moved on becomes a `ReviewAbandoned`.
#[allow(clippy::too_many_arguments)]
async fn run_review(
    reviewer: Arc<dyn Reviewer>,
    job: ReviewJob,
    stream: Arc<dyn StreamOps>,
    pending: ExecRef,
    strict: bool,
    events: mpsc::Sender<Event>,
    mut aggregate_cancel: watch::Receiver<bool>,
    mut review_cancel: watch::Receiver<bool>,
) {
    let identity = job.identity.clone();
    let terminal = crate::supervisor_helpers::delegated_status_terminal(&job.snapshot.status);
    let issue = job.issue.clone();
    let outcome = tokio::select! {
        _ = aggregate_cancel.changed() => None,
        _ = review_cancel.changed() => None,
        outcome = reviewer.review(job) => Some(outcome),
    };
    let Some(outcome) = outcome else {
        post(
            &events,
            Event {
                kind: Some(EventKind::ReviewAbandoned),
                identity,
                ..Default::default()
            },
        )
        .await;
        return;
    };
    if *aggregate_cancel.borrow() || !stream.parent_exec_current(&pending.exec_id) {
        post(
            &events,
            Event {
                kind: Some(EventKind::ReviewAbandoned),
                identity,
                ..Default::default()
            },
        )
        .await;
        return;
    }
    let (decision, error) = match outcome {
        Ok(decision) => (decision, String::new()),
        Err(error) => (degraded_decision(strict, terminal, &error), error),
    };
    post(
        &events,
        Event {
            kind: Some(EventKind::ReviewResult),
            identity,
            decision,
            issue,
            error,
            ..Default::default()
        },
    )
    .await;
}

async fn post(events: &mpsc::Sender<Event>, event: Event) {
    let _ = events.send(event).await;
}

/// The scheduler's snapshot as the state machine sees it. Scheduler times are
/// monotonic instants; the supervision view wants wall-clock times, so they
/// are read back as ages behind now.
pub fn scheduler_snapshot_to_snap(snapshot: &crate::delegation_scheduler::Snapshot) -> Snap {
    let as_wall = |instant: Option<tokio::time::Instant>| {
        instant.map(|at| OffsetDateTime::now_utc() - at.elapsed())
    };
    Snap {
        id: snapshot.id.clone(),
        parent_exec_id: snapshot.parent_exec_id.clone(),
        status: snapshot.status.name().to_owned(),
        supervision_status: snapshot.supervision_status.clone(),
        supervision_round: snapshot.supervision_round,
        model_id: snapshot.model_id.clone(),
        model_name: snapshot.model_name.clone(),
        model_group_id: snapshot.model_group_id.clone(),
        worker_role: snapshot.worker_role.clone(),
        execution_mode: snapshot.execution_mode.clone(),
        error: snapshot.error.clone(),
        output: snapshot.output.clone(),
        progress_summary: snapshot.progress_summary.clone(),
        tool_call_count: snapshot.tool_call_count,
        sequence: snapshot.sequence,
        checkpoint: snapshot.checkpoint.clone(),
        correction_count: snapshot.correction_count,
        retry_count: snapshot.retry_count,
        reassign_count: snapshot.reassign_count,
        escalate_count: snapshot.escalate_count,
        supervision_issue: snapshot.supervision_issue.clone(),
        started_at: as_wall(snapshot.started_at),
        finished_at: as_wall(snapshot.finished_at),
        updated_at: as_wall(Some(snapshot.updated_at)),
    }
}

/// The state machine's worker request as the scheduler takes it: the plain
/// fields plus the contract, the rest riding as opaque executor data.
pub fn worker_request_to_scheduler(
    request: &WorkerRequest,
) -> crate::delegation_scheduler::Request<WorkerRequest> {
    crate::delegation_scheduler::Request {
        id: request.id.clone(),
        description: request.description.clone(),
        parent_request: request.parent_request.clone(),
        parent_exec_id: request.parent_exec_id.clone(),
        workspace_hint: request.workspace_hint.clone(),
        queue_timeout: request.queue_timeout,
        timeout: request.timeout,
        contract: request.contract.clone(),
        model_id: request.model_id.clone(),
        model_name: request.model_name.clone(),
        model_group_id: request.model_group_id.clone(),
        subagent_type: request.subagent_type.clone(),
        execution_mode: request.execution_mode.clone(),
        runtime_supervision_round: request.runtime_supervision_round,
        runtime_correction_count: request.runtime_correction_count,
        runtime_retry_count: request.runtime_retry_count,
        runtime_reassign_count: request.runtime_reassign_count,
        runtime_escalate_count: request.runtime_escalate_count,
        runtime_supervision_issue: request.runtime_supervision_issue.clone(),
        runtime_progress_summary: request.runtime_progress_summary.clone(),
        data: request.clone(),
    }
}
