//! A batch of delegated workers from the moment they are submitted until the
//! batch ends, and the registry of running batches (Go `delegatedAggregate`
//! and `multitaskDelegationCoordinator` in `delegation_multitask.go`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::watch;

use crate::delegation_aggregate::{
    AggregateResult, WorkerResult, WorkerSnapshot, collect, duration_ms,
};
use crate::delegation_scheduler::{Request, Scheduler};

/// How long the Cursor client counts as unable to open a subagent bubble
/// after one failed, so workers go straight to running locally.
pub const CURSOR_BUBBLE_FALLBACK_WINDOW: Duration = Duration::from_secs(15 * 60);

/// What a worker is besides what the scheduler knows of it.
#[derive(Clone, Debug, Default)]
pub struct WorkerMeta {
    pub model_id: String,
    pub model_group_id: String,
    pub execution_mode: String,
}

/// A batch as it stood when its startup ended.
#[derive(Clone, Debug, Default)]
pub struct Startup {
    pub worker_ids: Vec<String>,
    pub submission_errors: Vec<WorkerResult>,
    pub canceled: bool,
    pub startup_done: bool,
}

/// How waiting for a batch ended.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Nobody is waiting for it any more: it was canceled or never started.
    Dropped,
    /// The wait itself broke; the message says how.
    Failed(String),
    Done(AggregateResult),
}

#[derive(Default)]
struct State {
    workers: Vec<(String, WorkerMeta)>,
    submission_errors: Vec<WorkerResult>,
    canceled: bool,
    startup_done: bool,
}

/// One Task's workers on a shared scheduler.
pub struct Batch<R> {
    id: String,
    scheduler: Scheduler<R>,
    state: Mutex<State>,
    cancel: watch::Sender<bool>,
}

impl<R: Clone + Send + Sync + 'static> Batch<R> {
    pub fn new(id: &str, scheduler: Scheduler<R>) -> Arc<Self> {
        Arc::new(Batch {
            id: id.trim().to_owned(),
            scheduler,
            state: Mutex::new(State::default()),
            cancel: watch::channel(false).0,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands a worker to the scheduler. A rejection is kept as that worker's
    /// failure and the batch goes on; false means the batch was canceled and
    /// no more should be submitted.
    pub fn submit_worker(&self, request: Request<R>, meta: WorkerMeta) -> bool {
        let mut state = self.state();
        if state.canceled {
            return false;
        }
        let task_id = request.id.clone();
        match self.scheduler.submit(request) {
            Ok(id) => state.workers.push((id, meta)),
            Err(error) => state.submission_errors.push(WorkerResult {
                task_id,
                model_id: meta.model_id,
                model_group_id: meta.model_group_id,
                execution_mode: meta.execution_mode,
                status: "failed".into(),
                error,
                ..Default::default()
            }),
        }
        true
    }

    fn snapshot_locked(state: &State) -> Startup {
        Startup {
            worker_ids: state.workers.iter().map(|(id, _)| id.clone()).collect(),
            submission_errors: state.submission_errors.clone(),
            canceled: state.canceled,
            startup_done: state.startup_done,
        }
    }

    /// Marks the submissions as over.
    pub fn finish_startup(&self) -> Startup {
        let mut state = self.state();
        state.startup_done = true;
        Self::snapshot_locked(&state)
    }

    pub fn is_canceled(&self) -> bool {
        self.state().canceled
    }

    /// Cancels every worker submitted so far and refuses more.
    pub fn cancel_tasks(&self) {
        let ids: Vec<String> = {
            let mut state = self.state();
            if !state.canceled {
                state.canceled = true;
                self.cancel.send_replace(true);
            }
            state.workers.iter().map(|(id, _)| id.clone()).collect()
        };
        for id in ids {
            let _ = self.scheduler.cancel(&id);
        }
    }

    /// The batch's result from what the scheduler holds now.
    pub fn collect(&self, startup: &Startup) -> AggregateResult {
        let metas: HashMap<String, WorkerMeta> = self.state().workers.iter().cloned().collect();
        let snapshots: Vec<Option<WorkerSnapshot>> = startup
            .worker_ids
            .iter()
            .map(|id| {
                let snapshot = self.scheduler.snapshot(id)?;
                let meta = metas.get(id).cloned().unwrap_or_default();
                Some(WorkerSnapshot {
                    id: snapshot.id.clone(),
                    model_id: meta.model_id,
                    model_group_id: meta.model_group_id,
                    execution_mode: meta.execution_mode,
                    status: snapshot.status.name().into(),
                    duration_ms: duration_ms(snapshot.started_at, snapshot.finished_at),
                    output: snapshot.output,
                    error: snapshot.error,
                    tool_call_count: snapshot.tool_call_count,
                })
            })
            .collect();
        collect(&self.id, &snapshots, startup.submission_errors.clone())
    }

    /// Waits for every worker to end and gathers the result.
    pub async fn wait(&self, startup: &Startup) -> Outcome {
        if !startup.startup_done {
            return Outcome::Dropped;
        }
        if startup.canceled {
            self.cancel_tasks();
            return Outcome::Dropped;
        }
        if !startup.worker_ids.is_empty() {
            let mut canceled = self.cancel.subscribe();
            let waited = tokio::select! {
                result = self.scheduler.wait_for_terminal(&startup.worker_ids) => Some(result),
                _ = canceled.wait_for(|canceled| *canceled) => None,
            };
            match waited {
                None => {
                    self.cancel_tasks();
                    return Outcome::Dropped;
                }
                Some(Err(error)) => {
                    return Outcome::Failed(format!(
                        "delegation aggregate {:?} wait failed: {error}",
                        self.id
                    ));
                }
                Some(Ok(())) => {}
            }
        }
        if self.is_canceled() {
            self.cancel_tasks();
            return Outcome::Dropped;
        }
        Outcome::Done(self.collect(startup))
    }
}

/// The batches that are running.
pub struct Registry<R> {
    batches: Mutex<HashMap<String, Arc<Batch<R>>>>,
}

impl<R> Default for Registry<R> {
    fn default() -> Self {
        Registry {
            batches: Mutex::new(HashMap::new()),
        }
    }
}

impl<R: Clone + Send + Sync + 'static> Registry<R> {
    fn batches(&self) -> MutexGuard<'_, HashMap<String, Arc<Batch<R>>>> {
        self.batches.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn register(&self, batch: Arc<Batch<R>>) -> Result<(), String> {
        let mut batches = self.batches();
        if batches.contains_key(&batch.id) {
            return Err(format!(
                "delegation aggregate {:?} already exists",
                batch.id
            ));
        }
        batches.insert(batch.id.clone(), batch);
        Ok(())
    }

    /// Forgets a batch, unless a newer one has taken its id.
    pub fn remove(&self, batch: &Arc<Batch<R>>) {
        let mut batches = self.batches();
        if batches
            .get(&batch.id)
            .is_some_and(|b| Arc::ptr_eq(b, batch))
        {
            batches.remove(&batch.id);
        }
    }

    pub fn len(&self) -> usize {
        self.batches().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Cancels a batch; whether one was running under that id.
    pub fn cancel(&self, id: &str) -> bool {
        let batch = self.batches().get(id.trim()).cloned();
        match batch {
            Some(batch) => {
                batch.cancel_tasks();
                true
            }
            None => false,
        }
    }

    /// Every batch still registered (Go iterating `coordinator.aggregates`).
    pub fn all(&self) -> Vec<Arc<Batch<R>>> {
        self.batches().values().cloned().collect()
    }
}

/// When the Cursor client stopped being able to open subagent bubbles.
#[derive(Default)]
pub struct BubbleFallback {
    until: Mutex<Option<Instant>>,
}

impl BubbleFallback {
    fn until(&self) -> MutexGuard<'_, Option<Instant>> {
        self.until.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether Cursor-mode workers should run locally for now.
    pub fn active(&self, now: Instant) -> bool {
        self.until().is_some_and(|until| now < until)
    }

    /// Starts the cooldown after a bubble could not be created.
    pub fn mark(&self, now: Instant) {
        *self.until() = Some(now + CURSOR_BUBBLE_FALLBACK_WINDOW);
    }
}

/// Whether a worker failed only because the client never opened its bubble,
/// before any work began, so it is safe to run again locally.
pub fn is_bubble_creation_timeout(error: Option<&str>) -> bool {
    error.is_some_and(|error| error.contains("Timeout waiting for bubble creation"))
}

/// What an executor must be able to do for a worker.
pub fn executor_capabilities(readonly: bool) -> Vec<&'static str> {
    let mut capabilities = vec!["read_workspace"];
    if !readonly {
        capabilities.push("write_workspace");
    }
    capabilities
}

/// The first line the card streams when a Task starts.
pub fn startup_delta_text(args_json: &str) -> String {
    let title = serde_json::from_str::<Value>(args_json)
        .ok()
        .and_then(|value| {
            value
                .get("description")?
                .as_str()
                .map(|text| text.trim().to_owned())
        })
        .unwrap_or_default();
    let title = if title.is_empty() {
        "委派任务"
    } else {
        &title
    };
    format!("任务已启动：{title}")
}

/// What decides whether a batch may still start on a stream.
#[derive(Clone, Debug, Default)]
pub struct StreamGate {
    /// The stream already ended, by status or phase.
    pub ended: bool,
    pub startup_canceled: bool,
    pub canceled_provider_pass: i64,
}

impl StreamGate {
    /// Whether startup for this provider pass is canceled. A cancellation
    /// that belongs to an earlier pass is spent by the first newer one.
    pub fn startup_canceled_for(&mut self, provider_pass: i64) -> bool {
        if self.ended {
            return true;
        }
        if !self.startup_canceled {
            return false;
        }
        if provider_pass <= self.canceled_provider_pass {
            return true;
        }
        self.startup_canceled = false;
        self.canceled_provider_pass = 0;
        false
    }

    /// Records that the stream's batches are being canceled in this pass.
    pub fn cancel_startup(&mut self, provider_pass: i64) {
        self.startup_canceled = true;
        if provider_pass > self.canceled_provider_pass {
            self.canceled_provider_pass = provider_pass;
        }
    }
}
