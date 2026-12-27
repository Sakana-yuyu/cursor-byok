//! A non-blocking scheduler for delegated tasks (Go
//! `delegation/scheduler.go`): tasks are registered at once, wait for one of a
//! fixed number of slots, run, and end as completed, failed, canceled or timed
//! out, each change published as a numbered snapshot others can wait on.
//!
//! The supervision contract rides on the request and the worker checkpoints
//! land here for the supervisor to read; results carry the executor attempt
//! list. What a request carries beyond what the scheduler reads is the
//! caller's `data`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;

use crate::delegation_sanitize::sanitize_text;

pub const DEFAULT_MAX_CONCURRENCY: usize = 4;
pub const DEFAULT_RETENTION_LIMIT: usize = 256;
pub const DEFAULT_RETENTION_AGE: Duration = Duration::from_secs(10 * 60);
/// The queue holds this many times the slots; more are refused at submit.
pub const DEFAULT_PENDING_MULTIPLIER: usize = 4;
pub const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// A running task that shows no progress for this long is timed out.
pub const EFFECTIVE_PROGRESS_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Completed,
    Failed,
    Canceled,
    TimedOut,
}

impl Status {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Status::Completed | Status::Failed | Status::Canceled | Status::TimedOut
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Canceled => "canceled",
            Status::TimedOut => "timed_out",
        }
    }
}

/// What the scheduler reads of a task; `data` is for the executor.
#[derive(Clone, Debug, Default)]
pub struct Request<R> {
    pub id: String,
    pub description: String,
    pub parent_request: String,
    pub parent_exec_id: String,
    pub workspace_hint: String,
    /// How long to wait for a slot; zero takes the default.
    pub queue_timeout: Duration,
    /// How long to run; zero is no limit.
    pub timeout: Duration,
    /// The supervision contract a supervised worker runs under; checkpoints
    /// are validated against it.
    pub contract: Option<crate::supervisor_helpers::WorkerContract>,
    pub model_id: String,
    pub model_name: String,
    pub model_group_id: String,
    pub subagent_type: String,
    pub execution_mode: String,
    /// The supervision metadata the aggregate seeds the snapshot with (Go
    /// `RuntimeSupervisionRound` and friends on `delegation.TaskRequest`).
    pub runtime_supervision_round: i64,
    pub runtime_correction_count: i64,
    pub runtime_retry_count: i64,
    pub runtime_reassign_count: i64,
    pub runtime_escalate_count: i64,
    pub runtime_supervision_issue: String,
    pub runtime_progress_summary: String,
    pub data: R,
}

/// The supervision counters a task accumulates (Go `SupervisionCounters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub corrections: i64,
    pub retries: i64,
    pub rounds: i64,
    pub checkpoints: i64,
}

#[derive(Clone, Debug, Default)]
pub struct TaskResult {
    pub output: String,
    pub error: Option<String>,
    pub tool_call_count: usize,
    /// Keyed facts the executor attaches (Go `TaskResult.Metadata`): the
    /// executor id that ran it, the previous output a failover carried.
    pub metadata: std::collections::HashMap<String, String>,
    /// Which executor produced the result (Go `TaskResult.ExecutorID`).
    pub executor_id: String,
    /// The attempts the result went through (Go `TaskResult.Attempts`).
    pub attempts: Vec<crate::executor_registry::AttemptSnapshot>,
    /// How the executor classified its own failure, when it did. Go recovers
    /// this with `errors.As` over the error's chain; a Rust error crosses
    /// the task boundary as a string, so the classification rides along
    /// instead — absent means terminal and not safe to retry, exactly what
    /// an unclassified Go error answers.
    pub failure_class: String,
    pub retry_safe: bool,
    pub error_code: String,
}

/// A task as others see it.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub id: String,
    pub description: String,
    pub parent_request_id: String,
    pub parent_exec_id: String,
    pub group_id: String,
    pub status: Status,
    pub output: String,
    pub error: String,
    pub tool_call_count: usize,
    pub event_id: String,
    pub sequence: u64,
    pub event_type: String,
    pub queued_at: Instant,
    pub started_at: Option<Instant>,
    pub finished_at: Option<Instant>,
    pub updated_at: Instant,
    /// The worker's latest checkpoint, when it runs supervised.
    pub checkpoint: Option<crate::loop_detector::Checkpoint>,
    pub supervision_status: String,
    pub supervision_round: i64,
    pub progress_summary: String,
    pub counters: Counters,
    pub model_id: String,
    pub model_name: String,
    pub model_group_id: String,
    pub worker_role: String,
    pub execution_mode: String,
    /// The supervision counters the aggregate stamped on the request (Go
    /// `CorrectionCount`/`RetryCount`/`ReassignCount`/`EscalateCount`).
    pub correction_count: i64,
    pub retry_count: i64,
    pub reassign_count: i64,
    pub escalate_count: i64,
    pub supervision_issue: String,
}

/// Tells an executor that its task was canceled or ran out of time.
#[derive(Clone)]
pub struct Cancel {
    task: watch::Receiver<bool>,
    execution: watch::Receiver<bool>,
}

impl Cancel {
    /// A token that never fires: for tests and for callers driving an
    /// executor outside the scheduler. The senders are gone at once, so
    /// `cancelled` returns immediately on it — drive with `is_cancelled`.
    pub fn detached() -> Self {
        let (_, task) = watch::channel(false);
        let (_, execution) = watch::channel(false);
        Cancel { task, execution }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.task.borrow() || *self.execution.borrow()
    }

    pub async fn cancelled(&mut self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            // A sender that is gone can signal nothing more: the task has ended.
            tokio::select! {
                changed = self.task.changed() => if changed.is_err() { return },
                changed = self.execution.changed() => if changed.is_err() { return },
            }
        }
    }
}

type BoxFuture = Pin<Box<dyn Future<Output = TaskResult> + Send>>;
pub type Executor<R> = Arc<dyn Fn(Cancel, Request<R>) -> BoxFuture + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub max_concurrency: usize,
    pub retention_limit: usize,
    pub retention_age: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_concurrency: 0,
            retention_limit: 0,
            retention_age: Duration::ZERO,
        }
    }
}

struct TaskState<R> {
    request: Request<R>,
    snapshot: Snapshot,
    result: TaskResult,
    cancel: watch::Sender<bool>,
    runner_done: bool,
    last_progress: Instant,
    checkpoint: Option<crate::loop_detector::Checkpoint>,
    counters: Counters,
}

struct State<R> {
    tasks: HashMap<String, TaskState<R>>,
    active: HashSet<String>,
    closed: bool,
    retention_base: usize,
    retention_margin: usize,
    retention_limit: usize,
    retention_age: Duration,
    task_sequence: u64,
    event_sequence: u64,
}

struct Inner<R> {
    max_concurrency: usize,
    slots: Arc<Semaphore>,
    executor: Executor<R>,
    state: Mutex<State<R>>,
    changed: watch::Sender<u64>,
}

pub struct Scheduler<R> {
    inner: Arc<Inner<R>>,
}

impl<R> Clone for Scheduler<R> {
    fn clone(&self) -> Self {
        Scheduler {
            inner: self.inner.clone(),
        }
    }
}

impl<R: Clone + Send + Sync + 'static> Scheduler<R> {
    pub fn new(config: Config, executor: Executor<R>) -> Self {
        let max = match config.max_concurrency {
            0 => DEFAULT_MAX_CONCURRENCY,
            n => n,
        };
        let limit = match config.retention_limit {
            0 => DEFAULT_RETENTION_LIMIT,
            n => n,
        };
        let age = if config.retention_age.is_zero() {
            DEFAULT_RETENTION_AGE
        } else {
            config.retention_age
        };
        Scheduler {
            inner: Arc::new(Inner {
                max_concurrency: max,
                slots: Arc::new(Semaphore::new(max)),
                executor,
                state: Mutex::new(State {
                    tasks: HashMap::new(),
                    active: HashSet::new(),
                    closed: false,
                    retention_base: limit,
                    retention_margin: 0,
                    retention_limit: limit,
                    retention_age: age,
                    task_sequence: 0,
                    event_sequence: 0,
                }),
                changed: watch::channel(0).0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State<R>> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a task and starts it without waiting for it to finish.
    pub fn submit(&self, mut request: Request<R>) -> Result<String, String> {
        request.id = request.id.trim().to_owned();
        let mut state = self.state();
        if request.id.is_empty() {
            state.task_sequence += 1;
            request.id = format!("delegated-{}", state.task_sequence);
        }
        if request.queue_timeout.is_zero() {
            request.queue_timeout = DEFAULT_QUEUE_TIMEOUT;
        }
        if state.closed {
            return Err("delegation scheduler is closed".into());
        }
        if state.tasks.contains_key(&request.id) {
            return Err(format!("delegated task {:?} already exists", request.id));
        }
        if state.active.contains(&request.id) {
            return Err(format!(
                "delegated task {:?} is still executing",
                request.id
            ));
        }
        let limit = self.inner.max_concurrency * DEFAULT_PENDING_MULTIPLIER;
        let pending = live_count(&state);
        if pending >= limit {
            return Err(format!(
                "delegation scheduler queue is full: {pending} pending tasks (limit {limit}); reduce batch size or wait for running tasks to finish"
            ));
        }
        let now = Instant::now();
        let group = first_non_empty(&[&request.parent_exec_id, &request.parent_request]);
        // Go `buildTaskSnapshot`: the supervision metadata is seeded from the
        // request's runtime stamps, the round falling back to the contract's.
        let mut worker_role = String::new();
        let mut supervision_round = request.runtime_supervision_round;
        if let Some(contract) = &request.contract {
            worker_role =
                first_non_empty(&[request.subagent_type.trim(), "generalPurpose"]).to_owned();
            if supervision_round <= 0 {
                supervision_round = contract.round;
            }
        }
        let snapshot = Snapshot {
            id: request.id.clone(),
            description: request.description.trim().to_owned(),
            parent_request_id: request.parent_request.trim().to_owned(),
            parent_exec_id: request.parent_exec_id.trim().to_owned(),
            group_id: group,
            status: Status::Queued,
            output: String::new(),
            error: String::new(),
            tool_call_count: 0,
            event_id: String::new(),
            sequence: 0,
            event_type: String::new(),
            queued_at: now,
            started_at: None,
            finished_at: None,
            updated_at: now,
            checkpoint: None,
            supervision_status: String::new(),
            supervision_round,
            progress_summary: request.runtime_progress_summary.trim().to_owned(),
            counters: Counters::default(),
            model_id: request.model_id.trim().to_owned(),
            model_name: request.model_name.trim().to_owned(),
            model_group_id: request.model_group_id.trim().to_owned(),
            worker_role,
            execution_mode: request.execution_mode.trim().to_owned(),
            correction_count: request.runtime_correction_count,
            retry_count: request.runtime_retry_count,
            reassign_count: request.runtime_reassign_count,
            escalate_count: request.runtime_escalate_count,
            supervision_issue: request.runtime_supervision_issue.trim().to_owned(),
        };
        let id = request.id.clone();
        state.tasks.insert(
            id.clone(),
            TaskState {
                request,
                snapshot,
                result: TaskResult::default(),
                cancel: watch::channel(false).0,
                runner_done: false,
                last_progress: now,
                checkpoint: None,
                counters: Counters::default(),
            },
        );
        state.active.insert(id.clone());
        self.prune(&mut state);
        self.publish(&mut state, &id);
        drop(state);
        let this = self.clone();
        let run_id = id.clone();
        tokio::spawn(async move { this.run(run_id).await });
        Ok(id)
    }

    async fn run(&self, id: String) {
        let mut executor_started = false;
        self.run_inner(&id, &mut executor_started).await;
        let mut state = self.state();
        if let Some(task) = state.tasks.get(&id) {
            task.cancel.send_replace(true);
        }
        if let Some(task) = state.tasks.get_mut(&id) {
            task.runner_done = true;
        }
        if !executor_started {
            state.active.remove(&id);
        }
        self.prune(&mut state);
    }

    async fn run_inner(&self, id: &str, executor_started: &mut bool) {
        let (mut task_cancel, queue_timeout) = {
            let state = self.state();
            let Some(task) = state.tasks.get(id) else {
                return;
            };
            (task.cancel.subscribe(), task.request.queue_timeout)
        };
        let permit = tokio::select! {
            permit = self.inner.slots.clone().acquire_owned() => permit.ok(),
            _ = wait_true(&mut task_cancel) => None,
            _ = tokio::time::sleep(queue_timeout) => {
                self.finish_from_context(id, true);
                return;
            }
        };
        let Some(permit) = permit else {
            self.finish_from_context(id, false);
            return;
        };
        let request = {
            let mut state = self.state();
            let Some(task) = state.tasks.get_mut(id) else {
                return;
            };
            if task.snapshot.status.is_terminal() {
                return;
            }
            if *task.cancel.borrow() {
                drop(state);
                self.finish_from_context(id, false);
                return;
            }
            task.snapshot.status = Status::Running;
            let now = Instant::now();
            task.snapshot.started_at = Some(now);
            task.last_progress = now;
            let request = task.request.clone();
            self.publish(&mut state, id);
            request
        };
        let (exec_tx, exec_rx) = watch::channel(false);
        let cancel = {
            let state = self.state();
            Cancel {
                task: state.tasks[id].cancel.subscribe(),
                execution: exec_rx,
            }
        };
        *executor_started = true;
        let this = self.clone();
        let watch_id = id.to_owned();
        tokio::spawn(async move { this.watch_progress(watch_id).await });
        let timeout = request.timeout;
        let workspace_hint = request.workspace_hint.clone();
        let executor = self.inner.executor.clone();
        let exec_id = id.to_owned();
        let handle = tokio::spawn(async move {
            let result = executor(cancel, request).await;
            drop(permit);
            result
        });
        let mut timed_out = false;
        let mut outcome: Option<Result<TaskResult, String>> = None;
        let mut join = handle;
        tokio::select! {
            joined = &mut join => {
                outcome = Some(joined.map_err(|error| {
                    if error.is_panic() { "executor panicked".to_owned() } else { error.to_string() }
                }));
            }
            _ = wait_true(&mut task_cancel) => {}
            _ = async {
                if timeout.is_zero() { std::future::pending::<()>().await } else { tokio::time::sleep(timeout).await }
            } => { timed_out = true; }
        }
        if outcome.is_none() {
            exec_tx.send_replace(true);
            // Go hands the slot back when the executor returns; ours does too
            // when it stops, so the executor is left to notice the signal.
            let this = self.clone();
            let end_id = exec_id.clone();
            tokio::spawn(async move {
                let _ = join.await;
                this.state().active.remove(&end_id);
            });
        } else {
            self.state().active.remove(&exec_id);
        }
        let result = match &outcome {
            Some(Ok(result)) => result.clone(),
            Some(Err(error)) => TaskResult {
                error: Some(error.clone()),
                ..TaskResult::default()
            },
            None => TaskResult {
                error: timed_out.then_some("context deadline exceeded".into()),
                ..TaskResult::default()
            },
        };
        let mut state = self.state();
        let Some(task) = state.tasks.get_mut(id) else {
            return;
        };
        if task.snapshot.status.is_terminal() {
            return;
        }
        task.snapshot.output = result.output.clone();
        task.snapshot.tool_call_count = result.tool_call_count;
        task.snapshot.finished_at = Some(Instant::now());
        task.result = result.clone();
        if outcome.is_none() {
            if timed_out {
                task.snapshot.status = Status::TimedOut;
                task.snapshot.error = "context deadline exceeded".into();
            } else {
                task.snapshot.status = Status::Canceled;
            }
        } else if let Some(error) = &result.error {
            task.snapshot.status = Status::Failed;
            task.snapshot.error = sanitize_text(error, &workspace_hint);
        } else {
            task.snapshot.status = Status::Completed;
        }
        self.publish(&mut state, id);
    }

    async fn watch_progress(&self, id: String) {
        let mut cancel = {
            let state = self.state();
            match state.tasks.get(&id) {
                Some(task) => task.cancel.subscribe(),
                None => return,
            }
        };
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = wait_true(&mut cancel) => return,
                _ = ticker.tick() => {}
            }
            let mut state = self.state();
            let Some(task) = state.tasks.get_mut(&id) else {
                return;
            };
            if task.snapshot.status.is_terminal() {
                return;
            }
            let last = if task.last_progress == task.snapshot.queued_at {
                task.snapshot.started_at.unwrap_or(task.last_progress)
            } else {
                task.last_progress
            };
            if last.elapsed() < EFFECTIVE_PROGRESS_TIMEOUT {
                continue;
            }
            // Go prints the five minutes as `5m0s`.
            let message = "无有效进展超时：连续 5m0s 没有新的 provider 事件、工具调用、工具结果、文件变更或有效 checkpoint".to_owned();
            task.snapshot.status = Status::TimedOut;
            task.snapshot.error = message.clone();
            task.snapshot.finished_at = Some(Instant::now());
            task.result.error = Some(message);
            task.cancel.send_replace(true);
            self.publish(&mut state, &id);
            return;
        }
    }

    fn finish_from_context(&self, id: &str, deadline: bool) {
        let mut state = self.state();
        let Some(task) = state.tasks.get_mut(id) else {
            return;
        };
        if task.snapshot.status.is_terminal() {
            return;
        }
        task.snapshot.finished_at = Some(Instant::now());
        if deadline {
            task.snapshot.status = Status::TimedOut;
            task.snapshot.error = "context deadline exceeded".into();
        } else {
            task.snapshot.status = Status::Canceled;
        }
        self.publish(&mut state, id);
    }

    /// Cancels one task; others are left alone.
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let mut state = self.state();
        if !state.tasks.contains_key(id) {
            return Err(format!("delegated task {id:?} not found"));
        }
        self.cancel_locked(&mut state, id);
        Ok(())
    }

    /// Cancels a task that has not ended; whether this call ended it.
    pub fn cancel_if_active(&self, id: &str) -> bool {
        let mut state = self.state();
        self.cancel_locked(&mut state, id)
    }

    fn cancel_locked(&self, state: &mut State<R>, id: &str) -> bool {
        let Some(task) = state.tasks.get_mut(id) else {
            return false;
        };
        if task.snapshot.status.is_terminal() {
            return false;
        }
        task.snapshot.status = Status::Canceled;
        task.snapshot.finished_at = Some(Instant::now());
        task.cancel.send_replace(true);
        self.publish(state, id);
        true
    }

    /// Notes a real event of a task, which postpones the no-progress timeout.
    pub fn mark_effective_progress(&self, id: &str) -> bool {
        let mut state = self.state();
        match state.tasks.get_mut(id.trim()) {
            Some(task) if !task.snapshot.status.is_terminal() => {
                task.last_progress = Instant::now();
                true
            }
            _ => false,
        }
    }

    /// Go `PublishCheckpoint`: a supervised worker's checkpoint, validated
    /// against the task's contract and folded into the published snapshot.
    pub fn publish_checkpoint(
        &self,
        id: &str,
        checkpoint: crate::loop_detector::Checkpoint,
    ) -> bool {
        use crate::loop_detector::{
            normalize_supervised_worker_checkpoint, normalize_worker_checkpoint,
        };
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        let mut checkpoint = normalize_worker_checkpoint(checkpoint);
        if checkpoint.task_id.trim().is_empty() || checkpoint.task_id.trim() != id {
            return false;
        }
        let mut state = self.state();
        let closed = state.closed;
        let Some(task) = state.tasks.get_mut(id) else {
            return false;
        };
        if closed || task.snapshot.status.is_terminal() {
            return false;
        }
        let Some(contract) = task.request.contract.clone() else {
            return false;
        };
        if contract.task_id.trim().is_empty()
            || checkpoint.task_id.trim() != contract.task_id.trim()
        {
            return false;
        }
        if contract.aggregate_id.trim().is_empty()
            || checkpoint.aggregate_id.trim().is_empty()
            || checkpoint.aggregate_id.trim() != contract.aggregate_id.trim()
        {
            return false;
        }
        if checkpoint.round > 0 && checkpoint.round != contract.round {
            return false;
        }
        if checkpoint.round <= 0 && contract.round > 0 {
            checkpoint.round = contract.round;
        }
        let mut checkpoint =
            normalize_supervised_worker_checkpoint(checkpoint, &contract.workspace_hint);
        let now = time::OffsetDateTime::now_utc();
        checkpoint.effective_progress_at = Some(resolve_effective_progress_at(
            task.checkpoint.as_ref(),
            &checkpoint,
            now,
        ));
        if task.checkpoint.is_none()
            || shows_effective_progress(task.checkpoint.as_ref().unwrap(), &checkpoint)
        {
            task.last_progress = Instant::now();
        }
        task.counters.checkpoints += 1;
        if checkpoint.round > task.counters.rounds {
            task.counters.rounds = checkpoint.round;
        }
        task.checkpoint = Some(checkpoint.clone());
        task.snapshot.checkpoint = Some(checkpoint.clone());
        task.snapshot.counters = task.counters;
        task.snapshot.supervision_status = checkpoint.phase.clone();
        task.snapshot.supervision_round = checkpoint.round;
        task.snapshot.progress_summary = checkpoint.progress_summary.clone();
        self.publish(&mut state, id);
        true
    }

    pub fn snapshot(&self, id: &str) -> Option<Snapshot> {
        self.state().tasks.get(id).map(|task| task.snapshot.clone())
    }

    pub fn result(&self, id: &str) -> Option<TaskResult> {
        self.state().tasks.get(id).map(|task| task.result.clone())
    }

    /// All tasks, oldest first.
    pub fn snapshots(&self) -> Vec<Snapshot> {
        let state = self.state();
        let mut items: Vec<Snapshot> = state
            .tasks
            .values()
            .map(|task| task.snapshot.clone())
            .collect();
        items.sort_by(|a, b| a.queued_at.cmp(&b.queued_at).then(a.id.cmp(&b.id)));
        items
    }

    /// Waits for a task's snapshot newer than `after`, or for it to end.
    pub async fn wait_for_task_update(&self, id: &str, after: u64) -> Result<Snapshot, String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("delegation wait task id is required".into());
        }
        let mut changes = self.inner.changed.subscribe();
        loop {
            let snapshot = self
                .snapshot(id)
                .ok_or_else(|| format!("delegated task {id:?} not found"))?;
            if snapshot.sequence > after || snapshot.status.is_terminal() {
                return Ok(snapshot);
            }
            if changes.changed().await.is_err() {
                return Err("delegation scheduler is gone".into());
            }
        }
    }

    /// Waits until every named task has ended.
    pub async fn wait_for_terminal(&self, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() {
            return Err("delegation wait task ids are required".into());
        }
        let mut trimmed = Vec::with_capacity(ids.len());
        for id in ids {
            let id = id.trim();
            if id.is_empty() {
                return Err("delegation wait task ids must not be blank".into());
            }
            trimmed.push(id.to_owned());
        }
        let mut changes = self.inner.changed.subscribe();
        loop {
            let mut all = true;
            for id in &trimmed {
                let snapshot = self
                    .snapshot(id)
                    .ok_or_else(|| format!("delegated task {id:?} not found"))?;
                all &= snapshot.status.is_terminal();
            }
            if all {
                return Ok(());
            }
            if changes.changed().await.is_err() {
                return Err("delegation scheduler is gone".into());
            }
        }
    }

    /// Keeps room for the largest batch's tasks above the live ones when old
    /// tasks are dropped.
    pub fn reserve_retention_margin(&self, margin: usize) {
        let mut state = self.state();
        if margin > state.retention_margin {
            state.retention_margin = margin;
        }
        self.prune(&mut state);
    }

    /// Cancels everything and refuses further tasks.
    pub fn close(&self) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        state.closed = true;
        let ids: Vec<String> = state.tasks.keys().cloned().collect();
        for id in ids {
            self.cancel_locked(&mut state, &id);
        }
        self.prune(&mut state);
    }

    fn publish(&self, state: &mut State<R>, id: &str) {
        state.event_sequence += 1;
        let sequence = state.event_sequence;
        if let Some(task) = state.tasks.get_mut(id) {
            task.snapshot.sequence = sequence;
            task.snapshot.event_id = format!("delegation-event-{sequence}");
            // Go `publishLocked`: the checkpoint's own phase first, then the
            // supervision status, then the plain task status.
            task.snapshot.event_type = match task.snapshot.checkpoint.as_ref() {
                Some(checkpoint) if !checkpoint.phase.is_empty() => checkpoint.phase.clone(),
                _ if !task.snapshot.supervision_status.is_empty() => {
                    task.snapshot.supervision_status.clone()
                }
                _ => task.snapshot.status.name().to_owned(),
            };
            if let Some(checkpoint) = task.snapshot.checkpoint.as_mut() {
                checkpoint.event_sequence = sequence;
            }
            task.snapshot.updated_at = Instant::now();
        }
        self.inner.changed.send_modify(|version| *version += 1);
    }

    fn prune(&self, state: &mut State<R>) {
        let mut limit = state.retention_base;
        let live_limit = live_count(state) + state.retention_margin;
        if live_limit > limit {
            limit = live_limit;
        }
        if limit == 0 {
            limit = DEFAULT_RETENTION_LIMIT;
        }
        state.retention_limit = limit;
        let mut pruned = false;
        let cutoff = Instant::now().checked_sub(state.retention_age);
        while state.tasks.len() > state.retention_limit {
            let mut oldest: Option<(String, Instant)> = None;
            for (id, task) in &state.tasks {
                let Some(finished) = task.snapshot.finished_at else {
                    continue;
                };
                if !task.runner_done || !task.snapshot.status.is_terminal() {
                    continue;
                }
                if cutoff.is_none_or(|cutoff| finished > cutoff) {
                    continue;
                }
                // Ties go to the smaller name so the choice does not vary.
                let older = |(other, time): &(String, Instant)| {
                    finished < *time || (finished == *time && *id < *other)
                };
                if oldest.as_ref().is_none_or(older) {
                    oldest = Some((id.clone(), finished));
                }
            }
            let Some((id, _)) = oldest else {
                break;
            };
            state.tasks.remove(&id);
            pruned = true;
        }
        if pruned {
            self.inner.changed.send_modify(|version| *version += 1);
        }
    }
}

fn live_count<R>(state: &State<R>) -> usize {
    state
        .tasks
        .values()
        .filter(|task| !task.runner_done || !task.snapshot.status.is_terminal())
        .count()
}

fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or("")
        .to_owned()
}

async fn wait_true(receiver: &mut watch::Receiver<bool>) {
    loop {
        if *receiver.borrow() {
            return;
        }
        if receiver.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Go `resolveCheckpointEffectiveProgressAt`: the clock keeps the earlier
/// time until the checkpoint shows real movement.
fn resolve_effective_progress_at(
    previous: Option<&crate::loop_detector::Checkpoint>,
    checkpoint: &crate::loop_detector::Checkpoint,
    now: time::OffsetDateTime,
) -> time::OffsetDateTime {
    if let Some(previous) = previous
        && let Some(previous_at) = previous.effective_progress_at
    {
        if shows_effective_progress(previous, checkpoint) {
            return now;
        }
        return previous_at;
    }
    now
}

/// Go `checkpointShowsEffectiveProgress`: any visible field moved.
fn shows_effective_progress(
    previous: &crate::loop_detector::Checkpoint,
    current: &crate::loop_detector::Checkpoint,
) -> bool {
    if current.progress_summary.trim() != previous.progress_summary.trim() {
        return true;
    }
    if current.blocker.trim() != previous.blocker.trim() {
        return true;
    }
    if current.phase != previous.phase {
        return true;
    }
    if current.changed_file_summaries.join("\x00") != previous.changed_file_summaries.join("\x00") {
        return true;
    }
    current.recent_tool_names.join("\x00") != previous.recent_tool_names.join("\x00")
}
