//! The multitask delegation coordinator (Go `multitaskDelegationCoordinator`
//! in `delegation_multitask.go`): the shell that decides whether a batch of
//! workers runs supervised and drives either path to its terminal payload.
//!
//! The heavy pieces live in their own modules — the unsupervised batch in
//! [`crate::delegation_batch`], the supervised aggregate in
//! [`crate::supervisor_coordinator`], the scheduler in
//! [`crate::delegation_scheduler`]. What remains here is the orchestration:
//! the supervision decision, the startup-cancel checks, the worker
//! submission loop, the await-and-deliver task, and the cancellation
//! surface the stream reaches for.
//!
//! The stream itself is behind [`StreamSink`]: Go reads and writes the
//! mutexed `ActiveStream` directly; in Rust the actor owns that state, so
//! the ongoing operations — startup-cancellation checks, the terminal
//! delivery, the failure terminalization — are what the shell can see.

use std::sync::{Arc, Mutex};

use crate::delegation_batch::{Batch, Outcome, Registry, WorkerMeta};
use crate::delegation_runtime::RuntimeConfig;
use crate::delegation_scheduler::Scheduler;
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::{Coordinator as Supervisor, ExecRef};

/// The ongoing operations a delegation needs from its parent stream (the
/// slice of Go's `ActiveStream` access the coordinator performs after the
/// dispatch itself).
pub trait StreamSink: Send + Sync {
    /// Go `delegatedStartupCanceledLocked`: the stream died, the turn ended,
    /// or a cancel already landed for this provider pass.
    fn startup_canceled(&self, provider_pass: i64) -> bool;
    /// Go `supervisedParentExecStillCurrent`: the aggregate's exec is still
    /// a pending `delegation_aggregate` in a live pass of its stream. The
    /// supervised path polls this at every decision point.
    fn parent_exec_current(&self, exec_id: &str) -> bool;
    /// Go `publishAggregateTerminal`'s post of the delegation result command.
    /// The backgrounded-aggregate absorption of the Go original belongs to
    /// the follow-up-cancel unit; the failure fallback here is fail_stream.
    fn deliver(
        &self,
        aggregate_id: &str,
        exec_id: &str,
        tool_call_id: &str,
        provider_pass: i64,
        payload: String,
    ) -> Result<(), String>;
    /// Go `failStreamIfNonTerminal` after a failed wait or delivery.
    fn fail_stream(&self, error: &str);
}

/// The coordinator: one scheduler shared by both paths, one supervisor for
/// the supervised ones, one registry for the plain batches. Cloneable —
/// every clone shares the inner state.
#[derive(Clone)]
pub struct Multitask {
    inner: Arc<Inner>,
}

struct Inner {
    scheduler: Scheduler<WorkerRequest>,
    supervisor: Supervisor,
    batches: Registry<WorkerRequest>,
    closed: Mutex<bool>,
}

impl Multitask {
    pub fn new(scheduler: Scheduler<WorkerRequest>, supervisor: Supervisor) -> Self {
        Multitask {
            inner: Arc::new(Inner {
                scheduler,
                supervisor,
                batches: Registry::default(),
                closed: Mutex::new(false),
            }),
        }
    }

    pub fn supervisor(&self) -> &Supervisor {
        &self.inner.supervisor
    }

    pub fn scheduler(&self) -> &Scheduler<WorkerRequest> {
        &self.inner.scheduler
    }

    fn closed(&self) -> bool {
        *self.inner.closed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Go `shouldUseSupervision`: whether this batch runs under reviews. A
    /// strict configuration with no supervisor model to run them is an
    /// error rather than a silent downgrade.
    pub fn should_use_supervision(
        &self,
        base: &WorkerRequest,
        config: &RuntimeConfig,
    ) -> Result<bool, String> {
        let config = config.clone().normalized();
        if !config.enabled || !config.supervision_enabled {
            return Ok(false);
        }
        let model_id =
            first_non_empty(&[config.supervisor_model_id.as_str(), base.model_id.as_str()]);
        if model_id.is_empty() {
            if config.strict_unavailable {
                return Err("delegation supervision requires a supervisor model".into());
            }
            return Ok(false);
        }
        // Go additionally requires the provider gateway to exist; in Rust the
        // reviewer is constructor-injected, so availability is decided when
        // the coordinator is built. Reviews that fail at runtime degrade.
        Ok(true)
    }

    /// Go `Start`: register the batch and set it running. `Ok(false)` means
    /// there was nothing to run; an error means the startup itself failed
    /// and the caller is expected to retire the pending exec.
    pub fn start(
        &self,
        stream: Arc<dyn StreamSink>,
        pending: ExecRef,
        base: WorkerRequest,
        workers: Vec<WorkerRequest>,
        config: RuntimeConfig,
    ) -> Result<bool, String> {
        if self.closed() {
            return Err("multitask delegation coordinator is closed".into());
        }
        if workers.is_empty() {
            return Ok(false);
        }
        self.inner.scheduler.reserve_retention_margin(workers.len());
        if self.should_use_supervision(&base, &config)? {
            // The supervised path owns its whole lifecycle; the startup
            // cancellation re-check happens inside the supervisor's start.
            if stream.startup_canceled(pending.provider_pass) {
                return Err(format!(
                    "delegation aggregate startup canceled for provider pass {}: provider loop interrupted",
                    pending.provider_pass
                ));
            }
            self.inner
                .supervisor
                .start(
                    SupervisorStream::new(stream),
                    pending,
                    base,
                    workers,
                    config,
                )
                .map(|_| true)
        } else {
            self.start_unsupervised(stream, pending, workers)
        }
    }

    /// The unsupervised branch of Go `Start`: register the batch, submit the
    /// workers one cancellation check at a time, and set the awaiter going.
    fn start_unsupervised(
        &self,
        stream: Arc<dyn StreamSink>,
        pending: ExecRef,
        workers: Vec<WorkerRequest>,
    ) -> Result<bool, String> {
        let aggregate_id = pending.exec_id.trim().to_owned();
        if stream.startup_canceled(pending.provider_pass) {
            return Err(format!(
                "delegation aggregate startup canceled for provider pass {}: provider loop interrupted",
                pending.provider_pass
            ));
        }
        let batch = Batch::new(&aggregate_id, self.inner.scheduler.clone());
        self.inner.batches.register(batch.clone())?;
        for worker in workers {
            if stream.startup_canceled(pending.provider_pass) {
                batch.cancel_tasks();
                break;
            }
            let meta = WorkerMeta {
                model_id: worker.model_id.clone(),
                model_group_id: worker.model_group_id.clone(),
                execution_mode: worker.execution_mode.clone(),
            };
            let request = crate::supervisor_coordinator::worker_request_to_scheduler(&worker);
            if !batch.submit_worker(request, meta) {
                break;
            }
        }
        let startup = batch.finish_startup();
        let coordinator = self.clone();
        tokio::spawn(async move {
            await_batch(coordinator, batch, startup, stream, pending).await;
        });
        Ok(true)
    }

    /// Go `CancelAggregate`: both paths are asked — the batch registry and
    /// the supervisor — because the id alone does not say which one holds it.
    pub fn cancel_aggregate(&self, aggregate_id: &str) {
        let aggregate_id = aggregate_id.trim();
        if aggregate_id.is_empty() {
            return;
        }
        self.inner.batches.cancel(aggregate_id);
        self.inner.supervisor.cancel(aggregate_id);
    }

    /// Go `CancelTask`: the supervised aggregates answer first; anything
    /// left falls to the scheduler's plain cancellation.
    pub async fn cancel_task(&self, task_id: &str) -> bool {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return false;
        }
        if self.inner.supervisor.cancel_task(task_id).await {
            return true;
        }
        self.inner.scheduler.cancel_if_active(task_id)
    }

    /// Go `Snapshots`: every task the scheduler still holds.
    pub fn snapshots(&self) -> Vec<crate::delegation_scheduler::Snapshot> {
        self.inner.scheduler.snapshots()
    }

    /// Go `Close`: nothing new starts, everything running is canceled.
    pub fn close(&self) {
        {
            let mut closed = self.inner.closed.lock().unwrap_or_else(|e| e.into_inner());
            if *closed {
                return;
            }
            *closed = true;
        }
        for batch in self.inner.batches.all() {
            batch.cancel_tasks();
        }
        self.inner.supervisor.close();
    }

    /// How many plain batches are still registered (the supervisor counts
    /// its own).
    pub fn active_batch_count(&self) -> usize {
        self.inner.batches.len()
    }

    /// Testing hook: forget a finished batch the way `await_batch` does.
    #[doc(hidden)]
    pub fn forget_batch(&self, batch: &Arc<Batch<WorkerRequest>>) {
        self.inner.batches.remove(batch);
    }
}

/// The batch awaiter (Go `awaitAggregate` plus `publishAggregateTerminal`):
/// the wait ends in the terminal payload delivered to the stream, a wait
/// failure terminalizes the stream, and a canceled batch delivers nothing.
async fn await_batch(
    coordinator: Multitask,
    batch: Arc<Batch<WorkerRequest>>,
    startup: crate::delegation_batch::Startup,
    stream: Arc<dyn StreamSink>,
    pending: ExecRef,
) {
    let aggregate_id = batch.id().to_owned();
    let outcome = batch.wait(&startup).await;
    // Go defers removeAggregate to the awaiter's exit: while the wait is in
    // flight the batch stays findable for cancellation.
    coordinator.inner.batches.remove(&batch);
    match outcome {
        Outcome::Dropped => {}
        Outcome::Failed(error) => stream.fail_stream(&error),
        Outcome::Done(result) => {
            let payload = result.to_json();
            if stream
                .deliver(
                    &aggregate_id,
                    &pending.exec_id,
                    &pending.tool_call_id,
                    pending.provider_pass,
                    payload,
                )
                .is_err()
            {
                // The backgrounded-aggregate absorption of Go's
                // publishAggregateTerminal is the follow-up-cancel unit's.
                stream.fail_stream("delegation aggregate result delivery failed");
            }
        }
    }
}

/// The supervisor coordinator speaks `StreamOps`; the multitask shell speaks
/// `StreamSink`. This is the same stream either way — the adapter only
/// renames the currency check.
struct SupervisorStream {
    sink: Arc<dyn StreamSink>,
}

impl SupervisorStream {
    fn new(sink: Arc<dyn StreamSink>) -> Arc<Self> {
        Arc::new(SupervisorStream { sink })
    }
}

impl crate::supervisor_coordinator::StreamOps for SupervisorStream {
    fn parent_exec_current(&self, exec_id: &str) -> bool {
        self.sink.parent_exec_current(exec_id)
    }

    fn deliver(
        &self,
        aggregate_id: &str,
        exec_id: &str,
        tool_call_id: &str,
        provider_pass: i64,
        payload: String,
    ) -> Result<(), String> {
        self.sink
            .deliver(aggregate_id, exec_id, tool_call_id, provider_pass, payload)
    }

    fn fail_stream(&self, error: &str) {
        self.sink.fail_stream(error);
    }
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or("")
}
