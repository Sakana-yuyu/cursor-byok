//! The per-aggregate supervision state machine (Go `supervisedAggregate`).
//!
//! One aggregate watches a batch of delegated workers: every worker snapshot
//! and review verdict arrives here as an [`Event`], serialized by the event
//! loop that owns the aggregate, so the state machine itself is plain
//! synchronous code. Everything outside the state machine — the scheduler,
//! the review model call, the stream the result is delivered to — sits behind
//! the [`Effects`] trait, which keeps the whole machine testable with fakes.

use std::collections::{BTreeMap, HashMap, HashSet};

use time::OffsetDateTime;

use crate::delegation_aggregate::AggregateResult;
use crate::delegation_runtime::RuntimeConfig;
use crate::delegation_sanitize::sanitize_text;
use crate::loop_detector::{self, Checkpoint, Contract as DetectorContract, Issue};
use crate::supervisor_decision::Decision;
use crate::supervisor_helpers::{
    Worker, WorkerContract, build_worker_contract, checkpoint_ready_for_review,
    checkpoint_supersedes_pending_review, current_progress_summary, delegated_status_terminal,
    issue_code_or_default, issue_summary, record_recent_tool_signatures, resolve_review_checkpoint,
    stale_event_reason, supervision_status_from_task_status, worker_snapshot_already_handled,
};
use crate::tool_result_replay::truncate_text;

fn first_non_empty(values: &[&str]) -> String {
    for value in values {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}

/// A worker run as the scheduler is asked to execute it (Go
/// `delegation.TaskRequest`). Most fields pass straight through; the state
/// machine decorates the supervision ones before each submission.
#[derive(Clone, Debug, Default)]
pub struct WorkerRequest {
    pub id: String,
    pub parent_request: String,
    pub parent_exec_id: String,
    pub args_json: Vec<u8>,
    pub prompt: String,
    pub description: String,
    pub subagent_type: String,
    /// What access the Task asked for (Go `TaskRequest.Readonly`): read-only
    /// workers need less of their executor.
    pub readonly: bool,
    pub run_in_background: bool,
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    pub max_mode: bool,
    pub contract: Option<WorkerContract>,
    pub model_group_id: String,
    pub execution_mode: String,
    pub workspace_hint: String,
    pub tool_permission: BTreeMap<String, bool>,
    /// How long the worker may wait for a scheduler slot (Go `QueueTimeout`).
    pub queue_timeout: std::time::Duration,
    pub timeout: std::time::Duration,
    /// The user's pick of subagent models, in the simplified form the fan-out
    /// filtering reads (Go carries the proto `RequestedModel`/
    /// `ModelDetails` slices; the selection logic only needs the ids).
    pub selected_models: Vec<String>,
    pub selected_model_details: Vec<crate::delegation_aggregate::ModelDetail>,
    pub runtime_supervision_round: i64,
    pub runtime_correction_count: i64,
    pub runtime_retry_count: i64,
    pub runtime_reassign_count: i64,
    pub runtime_escalate_count: i64,
    pub runtime_supervision_issue: String,
    pub runtime_progress_summary: String,
}

/// A worker as the scheduler last reported it (Go `delegation.TaskSnapshot`),
/// carrying the supervision metadata the state machine tracks.
#[derive(Clone, Debug, Default)]
pub struct Snap {
    pub id: String,
    pub parent_exec_id: String,
    pub status: String,
    pub supervision_status: String,
    pub supervision_round: i64,
    pub model_id: String,
    pub model_name: String,
    pub model_group_id: String,
    pub worker_role: String,
    pub execution_mode: String,
    pub error: String,
    pub output: String,
    pub progress_summary: String,
    pub tool_call_count: usize,
    pub sequence: u64,
    pub checkpoint: Option<Checkpoint>,
    pub correction_count: i64,
    pub retry_count: i64,
    pub reassign_count: i64,
    pub escalate_count: i64,
    pub supervision_issue: String,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub updated_at: Option<OffsetDateTime>,
}

/// A finished worker's result (Go `delegation.TaskResult`).
#[derive(Clone, Debug, Default)]
pub struct Result {
    pub output: String,
    pub error: String,
    pub metadata: BTreeMap<String, String>,
    pub tool_call_count: usize,
}

/// Who an event is about (Go `supervisorTaskIdentity`). The exact task id and
/// round pin one attempt, so events arriving for a replaced attempt are stale.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub aggregate_id: String,
    pub logical_id: String,
    pub task_id: String,
    pub parent_exec: String,
    pub provider_pass: i64,
    pub round: i64,
}

/// What happened outside the state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    WorkerCheckpoint,
    WorkerTerminal,
    ReviewAbandoned,
    ReviewResult,
    TaskCanceled,
    StartupComplete,
}

/// One thing the event loop feeds the state machine.
#[derive(Clone, Debug, Default)]
pub struct Event {
    pub kind: Option<EventKind>,
    pub identity: Identity,
    pub snapshot: Snap,
    pub result: Result,
    pub issue: Option<Issue>,
    pub decision: Decision,
    pub error: String,
    pub heartbeat: bool,
}

/// Cancels the in-flight review when called (Go `context.CancelFunc`).
pub type CancelReview = Box<dyn FnOnce() + Send>;

/// What a review pass needs, captured when it starts (Go `reviewTask`'s
/// inputs).
#[derive(Clone, Debug, Default)]
pub struct ReviewJob {
    pub identity: Identity,
    pub contract: WorkerContract,
    pub checkpoint: Checkpoint,
    pub snapshot: Snap,
    pub result: Result,
    pub issue: Option<Issue>,
    pub allowed: Vec<String>,
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    pub max_mode: bool,
}

/// What the coordinator remembers per task attempt for the runtime status
/// surface (Go `delegationTaskRuntimeState`).
#[derive(Clone, Debug, Default)]
pub struct RuntimeState {
    pub has_snapshot_override: bool,
    pub review_pending: bool,
    pub supervisor_model_name: String,
    pub reviewer_model_name: String,
    pub status: String,
    pub supervision_status: String,
    pub supervision_phase: String,
    pub issue_code: String,
    pub error: String,
    pub updated_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
}

/// The world outside the state machine.
pub trait Effects {
    /// Go `supervisedParentExecStillCurrent`: the parent stream's aggregate
    /// exec is still pending in a live pass.
    fn parent_current(&mut self) -> bool;
    /// Go `scheduler.Submit` of the fully decorated request.
    fn submit(&mut self, request: &WorkerRequest) -> std::result::Result<(), String>;
    /// Go `startWait`: begin watching the attempt's snapshots.
    fn start_wait(&mut self, identity: &Identity, checkpoint_interval: std::time::Duration);
    /// Start the review pass; the returned handle cancels it. The review's
    /// outcome comes back as a `ReviewResult`/`ReviewAbandoned` event.
    fn start_review(&mut self, job: ReviewJob) -> Option<CancelReview>;
    /// Go `scheduler.Snapshot`.
    fn snapshot(&mut self, task_id: &str) -> Option<Snap>;
    /// Go `scheduler.Result`.
    fn result(&mut self, task_id: &str) -> Option<Result>;
    /// Go `scheduler.CancelIfActive`.
    fn cancel_if_active(&mut self, task_id: &str);
    /// Go `coordinator.rememberRuntimeState`.
    fn remember_runtime_state(&mut self, task_id: &str, state: RuntimeState);
    /// Go `coordinator.forgetRuntimeState`.
    fn forget_runtime_state(&mut self, task_id: &str);
    /// Go `finish`'s `postStreamCommandAsync` of the delegation result.
    fn deliver(&mut self, payload: &str) -> std::result::Result<(), String>;
    /// Go `failStreamIfNonTerminal` after a failed delivery.
    fn fail_stream(&mut self, error: &str);
}

/// One logical worker and everything supervision knows about it (Go
/// `supervisedTaskState`).
pub struct TaskState {
    pub logical_id: String,
    pub current_task_id: String,
    pub current_request: WorkerRequest,
    pub contract: WorkerContract,
    pub round: i64,
    pub corrections: i64,
    pub retries: i64,
    pub reassignments: i64,
    pub escalated: bool,
    pub escalation_used: bool,
    pub last_snapshot: Snap,
    pub last_result: Result,
    pub last_issue: Option<Issue>,
    pub previous: Option<Checkpoint>,
    pub review_pending: bool,
    pub review_cancel: Option<CancelReview>,
    pub review_sequence: u64,
    pub last_reviewed_sequence: u64,
    pub deferred_worker_event: Option<Box<Event>>,
    pub canceled: bool,
    pub completed: bool,
    pub recent_signatures: Vec<String>,
    pub last_checkpoint_sequence: u64,
    pub attempt_task_ids: HashSet<String>,
}

impl TaskState {
    /// Go `taskOwnsAttemptLocked`: the id names the logical task or any of
    /// its attempts.
    pub fn owns_attempt(&self, task_id: &str) -> bool {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return false;
        }
        if self.current_task_id.trim() == task_id || self.logical_id.trim() == task_id {
            return true;
        }
        self.attempt_task_ids.contains(task_id)
    }

    /// Go `taskAttemptIDsLocked`: the current attempt first, then the rest.
    pub fn attempt_ids(&self) -> Vec<String> {
        let mut ids = Vec::with_capacity(self.attempt_task_ids.len() + 1);
        let mut seen = HashSet::new();
        let mut push = |id: &str| {
            let id = id.trim();
            if !id.is_empty() && seen.insert(id.to_owned()) {
                ids.push(id.to_owned());
            }
        };
        push(&self.current_task_id.clone());
        let mut rest: Vec<&String> = self.attempt_task_ids.iter().collect();
        rest.sort();
        for id in rest {
            push(id);
        }
        ids
    }
}

/// The decision a review failure degrades into (Go `reviewTask`'s error
/// branch): a review channel failure must not sink a worker that already
/// produced a result, unless strict mode says supervision is mandatory.
pub fn degraded_decision(strict: bool, worker_terminal: bool, error: &str) -> Decision {
    if !strict && worker_terminal {
        Decision {
            kind: "accept".into(),
            reason: "supervisor review failed; preserving terminal worker result".into(),
            summary: String::new(),
        }
    } else if !strict {
        Decision {
            kind: "continue".into(),
            reason: "supervisor review failed; continue worker without supervision".into(),
            summary: String::new(),
        }
    } else {
        Decision {
            kind: "circuit_open".into(),
            reason: error.trim().to_owned(),
            summary: String::new(),
        }
    }
}

/// Go `supervisorDecisionGuidance`.
pub fn decision_guidance(decision: &Decision) -> String {
    first_non_empty(&[&decision.summary, &decision.reason])
}

/// Go `rewriteDelegatedWorkerModel`: the args map with its model swapped;
/// anything undecodable passes through untouched.
pub fn rewrite_worker_model(args_json: &[u8], model_id: &str) -> Vec<u8> {
    let Ok(mut args) =
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(args_json)
    else {
        return args_json.to_vec();
    };
    args.insert(
        "model".to_owned(),
        serde_json::Value::String(model_id.trim().to_owned()),
    );
    serde_json::to_vec(&args).unwrap_or_else(|_| args_json.to_vec())
}

/// The state machine of one supervised aggregate (Go `supervisedAggregate`).
pub struct Aggregate {
    pub id: String,
    pub base: WorkerRequest,
    pub config: RuntimeConfig,
    pub provider_pass: i64,
    pub submission_errors: Vec<crate::delegation_aggregate::WorkerResult>,
    pub tasks: HashMap<String, TaskState>,
}

impl Aggregate {
    /// Go `newTaskState` over the batch: one logical task per worker, its
    /// contract built from the worker and the runtime limits.
    pub fn new(
        id: &str,
        base: WorkerRequest,
        workers: Vec<WorkerRequest>,
        config: RuntimeConfig,
        provider_pass: i64,
    ) -> Self {
        let mut tasks = HashMap::with_capacity(workers.len());
        for worker in workers {
            let contract = build_worker_contract(
                id,
                &Worker {
                    id: worker.id.clone(),
                    description: worker.description.clone(),
                    prompt: worker.prompt.clone(),
                    subagent_type: worker.subagent_type.clone(),
                    workspace_hint: worker.workspace_hint.clone(),
                    tool_permission: worker.tool_permission.clone(),
                    timeout: worker.timeout,
                },
                crate::supervisor_helpers::Limits {
                    max_corrections: config.max_corrections,
                    max_retries: config.max_retries,
                    max_rounds: config.max_rounds,
                },
            );
            let round = contract.round;
            let logical_id = worker.id.trim().to_owned();
            let mut attempt_task_ids = HashSet::new();
            attempt_task_ids.insert(logical_id.clone());
            let mut contract = contract;
            let mut request = worker;
            request.contract = Some(contract.clone());
            contract.round = round;
            tasks.insert(
                logical_id.clone(),
                TaskState {
                    logical_id: logical_id.clone(),
                    current_task_id: logical_id,
                    current_request: request,
                    contract,
                    round,
                    corrections: 0,
                    retries: 0,
                    reassignments: 0,
                    escalated: false,
                    escalation_used: false,
                    last_snapshot: Snap::default(),
                    last_result: Result::default(),
                    last_issue: None,
                    previous: None,
                    review_pending: false,
                    review_cancel: None,
                    review_sequence: 0,
                    last_reviewed_sequence: 0,
                    deferred_worker_event: None,
                    canceled: false,
                    completed: false,
                    recent_signatures: Vec::new(),
                    last_checkpoint_sequence: 0,
                    attempt_task_ids,
                },
            );
        }
        Aggregate {
            id: id.trim().to_owned(),
            base,
            config: config.normalized(),
            provider_pass,
            submission_errors: Vec::new(),
            tasks,
        }
    }

    /// Go `allTasksCompleted`.
    pub fn all_tasks_completed(&self) -> bool {
        if self.tasks.is_empty() {
            return true;
        }
        self.tasks
            .values()
            .all(|task| task.completed && !task.review_pending)
    }

    /// Go `matchIdentityLocked`: the live task this identity still names.
    fn match_identity(&self, identity: &Identity) -> Option<&TaskState> {
        if identity.aggregate_id.trim() != self.id || identity.parent_exec.trim() != self.id {
            return None;
        }
        let task = self.tasks.get(identity.logical_id.trim())?;
        if task.canceled || task.completed {
            return None;
        }
        if task.current_task_id.trim() != identity.task_id.trim() || task.round != identity.round {
            return None;
        }
        Some(task)
    }

    /// Go `snapshotIdentityMatches`: the snapshot belongs to this exact
    /// attempt of this round.
    fn snapshot_matches(&self, identity: &Identity, snapshot: &Snap) -> bool {
        if snapshot.id.trim() != identity.task_id.trim()
            || snapshot.parent_exec_id.trim() != identity.parent_exec.trim()
        {
            return false;
        }
        if snapshot.supervision_round != identity.round {
            return false;
        }
        if let Some(checkpoint) = &snapshot.checkpoint
            && checkpoint.round > 0
            && checkpoint.round != identity.round
        {
            return false;
        }
        true
    }

    /// Go `deferWorkerEventLocked`: while a review is pending, worker events
    /// queue behind it — at most one, the newest worth keeping.
    fn defer_worker_event(task: &mut TaskState, event: Event) {
        let mut sequence = event.snapshot.sequence;
        if let Some(checkpoint) = &event.snapshot.checkpoint
            && checkpoint.event_sequence > sequence
        {
            sequence = checkpoint.event_sequence;
        }
        let terminal = event.kind == Some(EventKind::WorkerTerminal);
        if sequence > 0 && task.review_sequence > 0 && sequence <= task.review_sequence && !terminal
        {
            return;
        }
        let supersedes = checkpoint_supersedes_pending_review(
            task.previous
                .as_ref()
                .map(|cp| (cp.event_sequence, cp.effective_progress_at)),
            event
                .snapshot
                .checkpoint
                .as_ref()
                .map(|cp| (cp.event_sequence, cp.effective_progress_at))
                .unwrap_or((0, None)),
        );
        if !terminal && !supersedes {
            return;
        }
        if let Some(current) = &task.deferred_worker_event {
            let mut current_sequence = current.snapshot.sequence;
            if let Some(checkpoint) = &current.snapshot.checkpoint
                && checkpoint.event_sequence > current_sequence
            {
                current_sequence = checkpoint.event_sequence;
            }
            let current_terminal = current.kind == Some(EventKind::WorkerTerminal);
            if current_terminal && !terminal {
                return;
            }
            if !terminal && sequence <= current_sequence {
                return;
            }
            if terminal && current_terminal && sequence < current_sequence {
                return;
            }
        }
        task.deferred_worker_event = Some(Box::new(event));
    }

    /// Go `handleEvent`.
    pub fn handle_event<E: Effects>(&mut self, effects: &mut E, event: Event) {
        match event.kind {
            Some(EventKind::WorkerCheckpoint) => self.handle_worker_checkpoint(effects, event),
            Some(EventKind::WorkerTerminal) => self.handle_worker_terminal(effects, event),
            Some(EventKind::ReviewAbandoned) => self.handle_review_abandoned(effects, event),
            Some(EventKind::ReviewResult) => self.handle_review_result(effects, event),
            _ => {}
        }
    }

    /// The detect input of Go `detectSupervisionIssue`.
    #[allow(clippy::too_many_arguments)]
    fn detect_issue(
        task: &TaskState,
        checkpoint: &Checkpoint,
        snapshot: &Snap,
        result: &Result,
        previous_checkpoint: Option<&Checkpoint>,
        previous_snapshot: &Snap,
        previous_result: &Result,
    ) -> Option<Issue> {
        let output_summary = truncate_text("Supervisor output", &result.output, 2048);
        loop_detector::detect_checkpoint_issue(loop_detector::Input {
            contract: Some(DetectorContract {
                scope: task.contract.scope.clone(),
                expected_output: task.contract.expected_output.clone(),
                done_criteria: task.contract.done_criteria.clone(),
                checkpoint_interval: task.contract.checkpoint_interval,
                workspace_hint: task.contract.workspace_hint.clone(),
            }),
            current: checkpoint.clone(),
            previous: previous_checkpoint.cloned(),
            tool_signature: String::new(),
            recent_tool_signatures: task.recent_signatures.clone(),
            changed_files: checkpoint.changed_file_summaries.clone(),
            error_text: first_non_empty(&[&snapshot.error, &result.error]),
            previous_error_text: first_non_empty(&[
                &previous_snapshot.error,
                &previous_result.error,
            ]),
            output_summary,
            previous_output_summary: truncate_text(
                "Supervisor output",
                &previous_result.output,
                2048,
            ),
            result_metadata: result.metadata.clone(),
            previous_result_metadata: previous_result.metadata.clone(),
            claimed_completion: snapshot.status == "completed",
            now: OffsetDateTime::now_utc(),
        })
    }

    /// Everything a review pass is started with, captured under the Go lock.
    fn review_job(
        &self,
        task: &TaskState,
        identity: &Identity,
        snapshot: &Snap,
        result: &Result,
        issue: Option<Issue>,
    ) -> ReviewJob {
        let mut model_id = first_non_empty(&[
            self.config.supervisor_model_id.as_str(),
            self.base.model_id.as_str(),
        ]);
        if delegated_status_terminal(&snapshot.status) {
            model_id = first_non_empty(&[&self.config.reviewer_model_id, &model_id]);
        }
        let contract = task.contract.clone();
        ReviewJob {
            identity: identity.clone(),
            checkpoint: resolve_review_checkpoint(
                contract.round,
                &crate::supervisor_helpers::Snapshot {
                    checkpoint: snapshot.checkpoint.clone(),
                    supervision_status: snapshot.supervision_status.clone(),
                    error: snapshot.error.clone(),
                    progress_summary: snapshot.progress_summary.clone(),
                    finished_at: snapshot.finished_at,
                },
            ),
            contract,
            snapshot: snapshot.clone(),
            result: result.clone(),
            issue,
            allowed: self.allowed_actions(Some(task), snapshot),
            model_name: first_non_empty(&[
                self.config
                    .model_names
                    .get(&model_id)
                    .map(String::as_str)
                    .unwrap_or(""),
                &model_id,
            ]),
            model_id,
            thinking_effort: self.base.thinking_effort.trim().to_owned(),
            max_mode: self.base.max_mode,
        }
    }

    /// Go `handleWorkerCheckpoint`.
    fn handle_worker_checkpoint<E: Effects>(&mut self, effects: &mut E, event: Event) {
        if !effects.parent_current() || event.snapshot.checkpoint.is_none() {
            return;
        }
        // Dispatch and startup checkpoints only report liveness; reviewing
        // them can replace a live worker before its first provider event.
        if !checkpoint_ready_for_review(event.snapshot.checkpoint.as_ref().unwrap()) {
            return;
        }
        let identity = event.identity.clone();
        if self.match_identity(&identity).is_none()
            || !self.snapshot_matches(&identity, &event.snapshot)
        {
            return;
        }
        let Some(task) = self.tasks.get_mut(identity.logical_id.trim()) else {
            return;
        };
        if !event.heartbeat
            && worker_snapshot_already_handled(event.snapshot.sequence, task.last_snapshot.sequence)
        {
            return;
        }
        if task.review_pending {
            Self::defer_worker_event(task, event);
            return;
        }
        let previous_snapshot = task.last_snapshot.clone();
        let previous_result = task.last_result.clone();
        let previous_checkpoint = task.previous.clone();
        let current_checkpoint = resolve_review_checkpoint(
            task.contract.round,
            &crate::supervisor_helpers::Snapshot {
                checkpoint: event.snapshot.checkpoint.clone(),
                supervision_status: event.snapshot.supervision_status.clone(),
                error: event.snapshot.error.clone(),
                progress_summary: event.snapshot.progress_summary.clone(),
                finished_at: event.snapshot.finished_at,
            },
        );
        if current_checkpoint.event_sequence > task.last_checkpoint_sequence {
            record_recent_tool_signatures(
                &mut task.recent_signatures,
                &current_checkpoint.recent_tool_names,
            );
            task.last_checkpoint_sequence = current_checkpoint.event_sequence;
        }
        let issue = Self::detect_issue(
            task,
            &current_checkpoint,
            &event.snapshot,
            &Result::default(),
            previous_checkpoint.as_ref(),
            &previous_snapshot,
            &previous_result,
        );
        task.last_snapshot = event.snapshot.clone();
        task.previous = Some(current_checkpoint.clone());
        self.apply_runtime_metadata(identity.logical_id.trim());
        let task = self.tasks.get_mut(identity.logical_id.trim()).unwrap();
        if issue.is_none() {
            task.last_issue = None;
            self.remember_task_runtime_state(effects, identity.logical_id.trim());
            return;
        }
        if current_checkpoint.event_sequence > 0
            && current_checkpoint.event_sequence <= task.last_reviewed_sequence
        {
            task.last_issue = None;
            self.remember_task_runtime_state(effects, identity.logical_id.trim());
            return;
        }
        let task = self.tasks.get_mut(identity.logical_id.trim()).unwrap();
        task.last_issue = issue.clone();
        task.review_pending = true;
        task.review_sequence = event.snapshot.sequence;
        if current_checkpoint.event_sequence > task.last_reviewed_sequence {
            task.last_reviewed_sequence = current_checkpoint.event_sequence;
        }
        let job = {
            let task = self.tasks.get(identity.logical_id.trim()).unwrap();
            self.review_job(task, &identity, &event.snapshot, &Result::default(), issue)
        };
        self.remember_task_runtime_state(effects, identity.logical_id.trim());
        if let Some(cancel) = effects.start_review(job)
            && let Some(task) = self.tasks.get_mut(identity.logical_id.trim())
        {
            task.review_cancel = Some(cancel);
        }
    }

    /// Go `handleWorkerTerminal`.
    fn handle_worker_terminal<E: Effects>(&mut self, effects: &mut E, event: Event) {
        let identity = event.identity.clone();
        if !effects.parent_current() {
            let matched = self.match_identity(&identity).is_some();
            if matched
                && event.error.is_empty()
                && let Some(task) = self.tasks.get_mut(identity.logical_id.trim())
            {
                task.last_snapshot = event.snapshot.clone();
                task.last_result = event.result.clone();
            }
            if !matched {
                return;
            }
            let reason = stale_event_reason(
                "stale worker result ignored after provider pass changed",
                &first_non_empty(&[&event.error, &event.snapshot.error]),
            );
            self.mark_task_abandoned(
                effects,
                identity.logical_id.trim(),
                "model_failure",
                &reason,
            );
            return;
        }
        if self.match_identity(&identity).is_none() {
            return;
        }
        {
            let task = self.tasks.get_mut(identity.logical_id.trim()).unwrap();
            if event.error.is_empty()
                && worker_snapshot_already_handled(
                    event.snapshot.sequence,
                    task.last_snapshot.sequence,
                )
            {
                return;
            }
            if task.review_pending {
                Self::defer_worker_event(task, event);
                return;
            }
        }
        if !event.error.is_empty() {
            self.mark_task_failed(
                effects,
                identity.logical_id.trim(),
                "model_failure",
                &event.error,
                false,
            );
            return;
        }
        // Re-check the identity against the result, as Go does after taking
        // the lock a second time.
        if self.match_identity(&identity).is_none()
            || !self.snapshot_matches(&identity, &event.snapshot)
        {
            return;
        }
        let job_and_issue = {
            let task = self.tasks.get_mut(identity.logical_id.trim()).unwrap();
            let previous_snapshot = task.last_snapshot.clone();
            let previous_result = task.last_result.clone();
            let previous_checkpoint = task.previous.clone();
            let current_checkpoint = resolve_review_checkpoint(
                task.contract.round,
                &crate::supervisor_helpers::Snapshot {
                    checkpoint: event.snapshot.checkpoint.clone(),
                    supervision_status: event.snapshot.supervision_status.clone(),
                    error: event.snapshot.error.clone(),
                    progress_summary: event.snapshot.progress_summary.clone(),
                    finished_at: event.snapshot.finished_at,
                },
            );
            record_recent_tool_signatures(
                &mut task.recent_signatures,
                &current_checkpoint.recent_tool_names,
            );
            let issue = Self::detect_issue(
                task,
                &current_checkpoint,
                &event.snapshot,
                &event.result,
                previous_checkpoint.as_ref(),
                &previous_snapshot,
                &previous_result,
            );
            task.last_snapshot = event.snapshot.clone();
            task.last_result = event.result.clone();
            task.last_issue = issue.clone();
            task.previous = Some(current_checkpoint.clone());
            task.review_pending = true;
            task.review_sequence = event.snapshot.sequence;
            if current_checkpoint.event_sequence > task.last_reviewed_sequence {
                task.last_reviewed_sequence = current_checkpoint.event_sequence;
            }
            let task = self.tasks.get(identity.logical_id.trim()).unwrap();
            self.review_job(task, &identity, &event.snapshot, &event.result, issue)
        };
        if let Some(cancel) = effects.start_review(job_and_issue)
            && let Some(task) = self.tasks.get_mut(identity.logical_id.trim())
        {
            task.review_cancel = Some(cancel);
        }
    }

    /// Go `takeReview`: clears the pending review and hands back the task id,
    /// the deferred worker event, and the review's sequence.
    fn take_review(&mut self, identity: &Identity) -> Option<(String, Option<Event>, u64)> {
        self.match_identity(identity)?;
        let task = self.tasks.get_mut(identity.logical_id.trim())?;
        if !task.review_pending {
            return None;
        }
        let review_cancel = task.review_cancel.take();
        let deferred = task.deferred_worker_event.take().map(|event| *event);
        let review_sequence = task.review_sequence;
        task.review_pending = false;
        task.review_sequence = 0;
        if let Some(cancel) = review_cancel {
            cancel();
        }
        Some((
            identity.logical_id.trim().to_owned(),
            deferred,
            review_sequence,
        ))
    }

    /// Go `latestWorkerEventAfterReview`: the worker moved on while the
    /// review ran, so its newest state replaces the stale review outcome.
    fn latest_worker_event_after_review<E: Effects>(
        &mut self,
        effects: &mut E,
        identity: &Identity,
        after_sequence: u64,
    ) -> Option<Event> {
        let snapshot = effects.snapshot(identity.task_id.trim())?;
        if snapshot.sequence <= after_sequence || !self.snapshot_matches(identity, &snapshot) {
            return None;
        }
        if delegated_status_terminal(&snapshot.status) {
            let result = effects.result(identity.task_id.trim()).unwrap_or_default();
            return Some(Event {
                kind: Some(EventKind::WorkerTerminal),
                identity: identity.clone(),
                snapshot,
                result,
                ..Default::default()
            });
        }
        let checkpoint = snapshot.checkpoint.clone()?;
        let task = self.tasks.get(identity.logical_id.trim())?;
        let supersedes = checkpoint_supersedes_pending_review(
            task.previous
                .as_ref()
                .map(|cp| (cp.event_sequence, cp.effective_progress_at)),
            (checkpoint.event_sequence, checkpoint.effective_progress_at),
        );
        if !supersedes {
            return None;
        }
        Some(Event {
            kind: Some(EventKind::WorkerCheckpoint),
            identity: identity.clone(),
            snapshot,
            ..Default::default()
        })
    }

    /// Go `handleReviewAbandoned`.
    fn handle_review_abandoned<E: Effects>(&mut self, effects: &mut E, event: Event) {
        let identity = event.identity.clone();
        let Some((logical_id, mut deferred, review_sequence)) = self.take_review(&identity) else {
            return;
        };
        if !effects.parent_current() {
            self.mark_task_abandoned(
                effects,
                &logical_id,
                "review_failure",
                "stale supervisor review ignored after provider pass changed",
            );
            return;
        }
        if deferred.is_none() {
            deferred = self.latest_worker_event_after_review(effects, &identity, review_sequence);
        }
        if let Some(deferred) = deferred {
            self.handle_event(effects, deferred);
            return;
        }
        let terminal = self
            .tasks
            .get(&logical_id)
            .map(|task| delegated_status_terminal(&task.last_snapshot.status))
            .unwrap_or(false);
        if terminal {
            self.settle_task(effects, &logical_id);
        } else {
            self.resume_task_after_review(effects, &logical_id);
        }
    }

    /// Go `handleReviewResult`.
    fn handle_review_result<E: Effects>(&mut self, effects: &mut E, event: Event) {
        let identity = event.identity.clone();
        let Some((logical_id, mut deferred, review_sequence)) = self.take_review(&identity) else {
            return;
        };
        if !effects.parent_current() {
            let reason = stale_event_reason(
                "stale supervisor review ignored after provider pass changed",
                &first_non_empty(&[
                    &event.decision.reason,
                    &event.error,
                    &issue_summary(event.issue.as_ref().map(|issue| issue.summary.as_str())),
                ]),
            );
            let code = issue_code_or_default(
                event.issue.as_ref().map(|issue| issue.code.as_str()),
                "review_failure",
            );
            self.mark_task_abandoned(effects, &logical_id, code, &reason);
            return;
        }
        if deferred.is_none() {
            deferred = self.latest_worker_event_after_review(effects, &identity, review_sequence);
        }
        if let Some(deferred) = deferred {
            self.handle_event(effects, deferred);
            return;
        }
        let decision = normalize_decision(event.decision.clone());
        if decision.kind.is_empty() {
            let reason = first_non_empty(&[&event.error, "supervisor decision was empty"]);
            self.mark_task_failed(effects, &logical_id, "review_failure", &reason, true);
            return;
        }
        let terminal = self
            .tasks
            .get(&logical_id)
            .map(|task| delegated_status_terminal(&task.last_snapshot.status))
            .unwrap_or(false);
        let completed = self
            .tasks
            .get(&logical_id)
            .map(|task| task.last_snapshot.status == "completed")
            .unwrap_or(false);
        match decision.kind.as_str() {
            "accept" => {
                if terminal {
                    self.settle_task(effects, &logical_id);
                } else {
                    self.resume_task_after_review(effects, &logical_id);
                }
            }
            "continue" => {
                if terminal && !completed {
                    let guidance = decision_guidance(&decision);
                    self.retry_task(effects, &logical_id, "continue_after_terminal", &guidance);
                } else if terminal {
                    self.settle_task(effects, &logical_id);
                } else {
                    self.resume_task_after_review(effects, &logical_id);
                }
            }
            "correct" => self.correct_task(effects, &logical_id, &decision),
            "retry" => {
                let guidance = decision_guidance(&decision);
                self.retry_task(effects, &logical_id, "retry", &guidance);
            }
            "reassign" => self.reassign_task(effects, &logical_id, &decision),
            "escalate" => self.escalate_task(effects, &logical_id, &decision),
            "circuit_open" => {
                let code = issue_code_or_default(
                    event.issue.as_ref().map(|issue| issue.code.as_str()),
                    "review_failure",
                );
                self.mark_task_failed(effects, &logical_id, code, &decision.reason, true);
            }
            _ => {
                let reason = first_non_empty(&[
                    &decision.reason,
                    "supervisor returned an unsupported decision",
                ]);
                self.mark_task_failed(effects, &logical_id, "review_failure", &reason, true);
            }
        }
    }

    /// Go `resumeTaskAfterReview`: the review passed the worker; nothing to
    /// do but clear the issue and remember the state.
    fn resume_task_after_review<E: Effects>(&mut self, effects: &mut E, logical_id: &str) {
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        task.last_issue = None;
        self.apply_runtime_metadata(logical_id);
        self.remember_task_runtime_state(effects, logical_id);
    }

    /// Go `correctTask`.
    fn correct_task<E: Effects>(&mut self, effects: &mut E, logical_id: &str, decision: &Decision) {
        let Some(task) = self.tasks.get(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        if task.corrections >= task.contract.max_corrections {
            self.mark_task_failed(
                effects,
                logical_id,
                "correction_limit",
                "supervisor correction limit exceeded",
                true,
            );
            return;
        }
        if task.round >= task.contract.max_rounds {
            self.mark_task_failed(
                effects,
                logical_id,
                "round_limit",
                "supervision round limit exceeded",
                true,
            );
            return;
        }
        let guidance = decision_guidance(decision);
        self.spawn_followup(effects, logical_id, "correct", &guidance, "", "", "");
    }

    /// Go `retryTask`.
    fn retry_task<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        reason: &str,
        prompt: &str,
    ) {
        let Some(task) = self.tasks.get(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        if task.retries >= task.contract.max_retries {
            self.mark_task_failed(
                effects,
                logical_id,
                "retry_limit",
                "supervisor retry limit exceeded",
                true,
            );
            return;
        }
        if task.round >= task.contract.max_rounds {
            self.mark_task_failed(
                effects,
                logical_id,
                "round_limit",
                "supervision round limit exceeded",
                true,
            );
            return;
        }
        self.spawn_followup(effects, logical_id, reason, prompt, "", "", "");
    }

    /// Go `reassignTask`.
    fn reassign_task<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        decision: &Decision,
    ) {
        if !self.config.allow_reassign {
            self.mark_task_failed(
                effects,
                logical_id,
                "review_failure",
                "supervisor reassignment is disabled",
                true,
            );
            return;
        }
        let Some(task) = self.tasks.get(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        if task.round >= task.contract.max_rounds {
            self.mark_task_failed(
                effects,
                logical_id,
                "round_limit",
                "supervision round limit exceeded",
                true,
            );
            return;
        }
        let (model_id, group_id, execution_mode, reason) = self.next_reassigned_model(logical_id);
        if model_id.is_empty() {
            let reason = first_non_empty(&[&reason, "no reassignment target is available"]);
            self.mark_task_failed(effects, logical_id, "model_failure", &reason, true);
            return;
        }
        let guidance = decision_guidance(decision);
        self.spawn_followup(
            effects,
            logical_id,
            "reassign",
            &guidance,
            &model_id,
            &group_id,
            &execution_mode,
        );
    }

    /// Go `escalateTask`.
    fn escalate_task<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        decision: &Decision,
    ) {
        if !self.config.allow_escalate {
            self.mark_task_failed(
                effects,
                logical_id,
                "review_failure",
                "supervisor escalation is disabled",
                true,
            );
            return;
        }
        let Some(task) = self.tasks.get(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        if task.escalation_used {
            self.mark_task_failed(
                effects,
                logical_id,
                "review_failure",
                "supervisor escalation already used",
                true,
            );
            return;
        }
        if task.round >= task.contract.max_rounds {
            self.mark_task_failed(
                effects,
                logical_id,
                "round_limit",
                "supervision round limit exceeded",
                true,
            );
            return;
        }
        let model_id = first_non_empty(&[
            &self.config.reviewer_model_id,
            &self.config.supervisor_model_id,
            &self.base.model_id,
        ]);
        if model_id.is_empty() {
            self.mark_task_failed(
                effects,
                logical_id,
                "model_failure",
                "no escalation model is available",
                true,
            );
            return;
        }
        let execution_mode =
            first_non_empty(&[task.current_request.execution_mode.as_str(), "auto"]);
        let (group_id, execution_mode) =
            self.resolve_configured_model_route(&model_id, &execution_mode);
        let guidance = decision_guidance(decision);
        self.spawn_followup(
            effects,
            logical_id,
            "escalate",
            &guidance,
            &model_id,
            &group_id,
            &execution_mode,
        );
    }

    /// Go `spawnFollowup`: retire the current attempt and submit the next
    /// round, rolling the bookkeeping back when the submission fails.
    #[allow(clippy::too_many_arguments)]
    fn spawn_followup<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        reason: &str,
        prompt: &str,
        model_id: &str,
        group_override: &str,
        execution_mode: &str,
    ) {
        // The group permissions depend only on the arguments, so they are
        // resolved before the task borrow begins.
        let group_permissions = if !model_id.trim().is_empty() && !group_override.trim().is_empty()
        {
            self.tool_permissions_for_group(group_override)
        } else {
            None
        };
        let model_name = if model_id.trim().is_empty() {
            String::new()
        } else {
            first_non_empty(&[
                self.config
                    .model_names
                    .get(model_id.trim())
                    .map(String::as_str)
                    .unwrap_or(""),
                model_id,
            ])
        };
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        let previous_task_id = task.current_task_id.clone();
        let previous_request = task.current_request.clone();
        let previous_round = task.round;
        let previous_contract = task.contract.clone();
        let previous_corrections = task.corrections;
        let previous_retries = task.retries;
        let previous_reassignments = task.reassignments;
        let previous_escalated = task.escalated;
        let previous_escalation_used = task.escalation_used;
        match reason.trim() {
            "correct" => task.corrections += 1,
            "retry" | "continue_after_terminal" => task.retries += 1,
            "reassign" => task.reassignments += 1,
            "escalate" => {
                task.escalation_used = true;
                task.escalated = true;
            }
            _ => {}
        }
        task.round += 1;
        task.contract.round = task.round;
        let mut request = task.current_request.clone();
        request.id = format!("{}-r{}", task.logical_id, task.round);
        if !model_id.trim().is_empty() {
            request.model_id = model_id.trim().to_owned();
            request.model_name = model_name;
            request.args_json = rewrite_worker_model(&request.args_json, &request.model_id);
            request.model_group_id = group_override.trim().to_owned();
            request.execution_mode = normalize_execution_mode(&first_non_empty(&[
                execution_mode,
                &request.execution_mode,
                "auto",
            ]));
            if !request.model_group_id.is_empty() {
                request.tool_permission = group_permissions.unwrap_or_default();
            }
        } else {
            if !group_override.trim().is_empty() {
                request.model_group_id = group_override.trim().to_owned();
            }
            if !execution_mode.trim().is_empty() {
                request.execution_mode = normalize_execution_mode(execution_mode);
            }
        }
        task.contract.allowed_tools =
            crate::supervisor_helpers::allowed_tool_names(&request.tool_permission)
                .unwrap_or_default();
        task.current_task_id = request.id.clone();
        task.current_request = request;
        task.attempt_task_ids.insert(task.current_task_id.clone());
        task.review_sequence = 0;
        task.deferred_worker_event = None;
        effects.cancel_if_active(&previous_task_id);
        effects.forget_runtime_state(&previous_task_id);
        if let Err(error) = self.submit_attempt(effects, logical_id, reason, prompt) {
            let task = self.tasks.get_mut(logical_id).unwrap();
            task.current_task_id = previous_task_id;
            task.current_request = previous_request;
            task.round = previous_round;
            task.contract = previous_contract;
            task.corrections = previous_corrections;
            task.retries = previous_retries;
            task.reassignments = previous_reassignments;
            task.escalated = previous_escalated;
            task.escalation_used = previous_escalation_used;
            if error == SubmitOutcome::Canceled {
                return;
            }
            if error == SubmitOutcome::Interrupted || !effects.parent_current() {
                self.cancel_tasks(effects);
                return;
            }
            self.mark_task_failed(effects, logical_id, "model_failure", error.message(), false);
        }
    }

    /// Go `submitAttempt`: decorate the request with the runtime supervision
    /// metadata and hand it to the scheduler, then start watching it.
    pub fn submit_attempt<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        reason: &str,
        extra_prompt: &str,
    ) -> std::result::Result<(), SubmitOutcome> {
        if !effects.parent_current() {
            return Err(SubmitOutcome::Interrupted);
        }
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return Err(SubmitOutcome::Failed(
                "supervised task is unavailable".into(),
            ));
        };
        if task.canceled || task.completed {
            return Err(SubmitOutcome::Canceled);
        }
        let mut request = task.current_request.clone();
        request.parent_request = self.base.parent_request.trim().to_owned();
        request.parent_exec_id = self.id.clone();
        request.id = task.current_task_id.trim().to_owned();
        task.contract.aggregate_id = self.id.clone();
        task.contract.task_id = request.id.clone();
        task.contract.round = task.round;
        request.contract = Some(task.contract.clone());
        request.runtime_supervision_round = task.round;
        request.runtime_correction_count = task.corrections;
        request.runtime_retry_count = task.retries;
        request.runtime_reassign_count = task.reassignments;
        request.runtime_escalate_count = i64::from(task.escalated);
        request.runtime_supervision_issue = issue_code_or_default(
            task.last_issue.as_ref().map(|issue| issue.code.as_str()),
            "",
        )
        .to_owned();
        request.runtime_progress_summary =
            current_progress_summary(&crate::supervisor_helpers::Snapshot {
                checkpoint: task.last_snapshot.checkpoint.clone(),
                supervision_status: task.last_snapshot.supervision_status.clone(),
                error: task.last_snapshot.error.clone(),
                progress_summary: task.last_snapshot.progress_summary.clone(),
                finished_at: task.last_snapshot.finished_at,
            });
        let extra_prompt = extra_prompt.trim();
        if !extra_prompt.is_empty() {
            request.prompt = format!(
                "{}\n\nSupervisor correction:\n{}",
                request.prompt.trim(),
                extra_prompt
            )
            .trim()
            .to_owned();
        }
        task.current_request = request.clone();
        let task_id = task.current_task_id.trim().to_owned();
        let round = task.round;
        let checkpoint_interval = if task.contract.checkpoint_interval.is_zero() {
            crate::loop_detector::DEFAULT_CHECKPOINT_INTERVAL
        } else {
            task.contract.checkpoint_interval
        };
        if let Err(error) = effects.submit(&request) {
            return Err(SubmitOutcome::Failed(error));
        }
        effects.start_wait(
            &Identity {
                aggregate_id: self.id.clone(),
                logical_id: logical_id.trim().to_owned(),
                task_id,
                parent_exec: self.id.clone(),
                provider_pass: self.provider_pass,
                round,
            },
            checkpoint_interval,
        );
        let _ = reason;
        Ok(())
    }

    /// Go `dispatchInitialWorkers`: submit every worker once; a loop
    /// interrupt cancels the batch, any other failure sinks just its task.
    pub fn dispatch_initial_workers<E: Effects>(&mut self, effects: &mut E) {
        let logical_ids: Vec<String> = self.tasks.keys().cloned().collect();
        for logical_id in logical_ids {
            if !effects.parent_current() {
                self.cancel_tasks(effects);
                return;
            }
            if let Err(error) = self.submit_attempt(effects, &logical_id, "initial", "") {
                if error == SubmitOutcome::Interrupted || !effects.parent_current() {
                    self.cancel_tasks(effects);
                    return;
                }
                if error != SubmitOutcome::Canceled {
                    self.mark_task_failed(
                        effects,
                        &logical_id,
                        "model_failure",
                        error.message(),
                        false,
                    );
                }
            }
        }
    }

    /// Go `nextReassignedModelLocked`: the first enabled model that is not
    /// the worker's current one, preferring the configured worker group.
    fn next_reassigned_model(&self, logical_id: &str) -> (String, String, String, String) {
        let Some(task) = self.tasks.get(logical_id) else {
            return (
                String::new(),
                String::new(),
                String::new(),
                "no task is available".into(),
            );
        };
        let current_model_id = task.current_request.model_id.trim();
        let current_group_id = task.current_request.model_group_id.trim();
        let preferred_group = self.config.worker_group_id.trim();
        if !preferred_group.is_empty() {
            for group in &self.config.groups {
                if !group.enabled || group.id.trim() != preferred_group {
                    continue;
                }
                for model_id in &group.model_ids {
                    let model_id = model_id.trim();
                    if model_id.is_empty()
                        || (model_id == current_model_id && group.id.trim() == current_group_id)
                    {
                        continue;
                    }
                    return (
                        model_id.to_owned(),
                        group.id.trim().to_owned(),
                        normalize_execution_mode(&group.execution_mode),
                        String::new(),
                    );
                }
                return (
                    String::new(),
                    String::new(),
                    String::new(),
                    format!(
                        "no eligible reassignment target is configured in worker group {preferred_group:?}"
                    ),
                );
            }
            return (
                String::new(),
                String::new(),
                String::new(),
                format!("worker group {preferred_group:?} has no enabled reassignment candidates"),
            );
        }
        for group in &self.config.groups {
            if !group.enabled {
                continue;
            }
            for model_id in &group.model_ids {
                let model_id = model_id.trim();
                if model_id.is_empty() || model_id == current_model_id {
                    continue;
                }
                return (
                    model_id.to_owned(),
                    group.id.trim().to_owned(),
                    normalize_execution_mode(&group.execution_mode),
                    String::new(),
                );
            }
        }
        (
            String::new(),
            String::new(),
            String::new(),
            "no reassignment target is available".into(),
        )
    }

    /// Go `resolveConfiguredModelRoute`: the group a model belongs to, with
    /// the group's execution mode.
    fn resolve_configured_model_route(
        &self,
        model_id: &str,
        fallback_execution_mode: &str,
    ) -> (String, String) {
        let fallback = normalize_execution_mode(fallback_execution_mode);
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return (String::new(), fallback);
        }
        for group in &self.config.groups {
            if !group.enabled {
                continue;
            }
            if group
                .model_ids
                .iter()
                .any(|candidate| candidate.trim() == model_id)
            {
                return (
                    group.id.trim().to_owned(),
                    normalize_execution_mode(&group.execution_mode),
                );
            }
        }
        (String::new(), fallback)
    }

    /// Go `toolPermissionsForGroup`.
    fn tool_permissions_for_group(&self, group_id: &str) -> Option<BTreeMap<String, bool>> {
        let group_id = group_id.trim();
        if group_id.is_empty() {
            return None;
        }
        for group in &self.config.groups {
            if group.id.trim() == group_id {
                if group.tool_permissions.is_empty() {
                    return None;
                }
                return Some(
                    group
                        .tool_permissions
                        .iter()
                        .map(|(k, v)| (k.clone(), *v))
                        .collect(),
                );
            }
        }
        None
    }

    /// Go `allowedActions`: what the review may decide given the counters.
    pub fn allowed_actions(&self, task: Option<&TaskState>, snapshot: &Snap) -> Vec<String> {
        let mut actions = vec!["accept".to_owned(), "circuit_open".to_owned()];
        let Some(task) = task else {
            return actions;
        };
        let can_continue =
            !delegated_status_terminal(&snapshot.status) || snapshot.status == "completed";
        let can_spawn = task.round < task.contract.max_rounds;
        let can_retry = can_spawn && task.retries < task.contract.max_retries;
        let can_correct = can_spawn && task.corrections < task.contract.max_corrections;
        if can_continue || can_retry {
            actions.push("continue".into());
        }
        if can_correct {
            actions.push("correct".into());
        }
        if can_retry {
            actions.push("retry".into());
        }
        if self.config.allow_reassign && can_spawn {
            let (model_id, ..) = self.next_reassigned_model(&task.logical_id);
            if !model_id.is_empty() {
                actions.push("reassign".into());
            }
        }
        if self.config.allow_escalate && can_spawn && !task.escalation_used {
            let model_id = first_non_empty(&[
                &self.config.reviewer_model_id,
                &self.config.supervisor_model_id,
                &self.base.model_id,
            ]);
            if !model_id.is_empty() {
                actions.push("escalate".into());
            }
        }
        actions
    }

    /// Go `applyTaskRuntimeMetadata`: the request's identity facts copied
    /// onto the last snapshot.
    fn apply_runtime_metadata(&mut self, logical_id: &str) {
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        let issue_code = issue_code_or_default(
            task.last_issue.as_ref().map(|issue| issue.code.as_str()),
            "",
        );
        task.last_snapshot.id = first_non_empty(&[&task.current_task_id, &task.last_snapshot.id]);
        task.last_snapshot.model_id =
            first_non_empty(&[&task.current_request.model_id, &task.last_snapshot.model_id]);
        task.last_snapshot.model_name = first_non_empty(&[
            &task.current_request.model_name,
            &task.last_snapshot.model_name,
        ]);
        task.last_snapshot.model_group_id = first_non_empty(&[
            &task.current_request.model_group_id,
            &task.last_snapshot.model_group_id,
        ]);
        task.last_snapshot.worker_role = first_non_empty(&[
            &task.current_request.subagent_type,
            &task.contract.role,
            "generalPurpose",
        ]);
        task.last_snapshot.execution_mode = first_non_empty(&[
            &task.current_request.execution_mode,
            &task.last_snapshot.execution_mode,
        ]);
        task.last_snapshot.supervision_round = task.round;
        task.last_snapshot.correction_count = task.corrections;
        task.last_snapshot.retry_count = task.retries;
        task.last_snapshot.reassign_count = task.reassignments;
        task.last_snapshot.escalate_count = i64::from(task.escalated);
        task.last_snapshot.supervision_issue = issue_code.to_owned();
        task.last_snapshot.progress_summary =
            current_progress_summary(&crate::supervisor_helpers::Snapshot {
                checkpoint: task.last_snapshot.checkpoint.clone(),
                supervision_status: task.last_snapshot.supervision_status.clone(),
                error: task.last_snapshot.error.clone(),
                progress_summary: task.last_snapshot.progress_summary.clone(),
                finished_at: task.last_snapshot.finished_at,
            });
    }

    /// Go `rememberTaskRuntimeState`.
    fn remember_task_runtime_state<E: Effects>(&mut self, effects: &mut E, logical_id: &str) {
        self.apply_runtime_metadata(logical_id);
        let Some(task) = self.tasks.get(logical_id) else {
            return;
        };
        let task_id = task.current_task_id.trim().to_owned();
        let state = self.runtime_state_for_task(task, true);
        effects.remember_runtime_state(&task_id, state);
    }

    /// Go `delegationTaskRuntimeStateForTask`.
    fn runtime_state_for_task(&self, task: &TaskState, snapshot_override: bool) -> RuntimeState {
        let supervisor_model_id =
            first_non_empty(&[&self.config.supervisor_model_id, &self.base.model_id]);
        let supervisor_model_name = first_non_empty(&[
            self.config
                .model_names
                .get(&supervisor_model_id)
                .map(String::as_str)
                .unwrap_or(""),
            &self.base.model_name,
            &self.base.model_id,
        ]);
        let reviewer_model_id = first_non_empty(&[
            &self.config.reviewer_model_id,
            &supervisor_model_id,
            &self.base.model_id,
        ]);
        let reviewer_model_name = first_non_empty(&[
            self.config
                .model_names
                .get(&reviewer_model_id)
                .map(String::as_str)
                .unwrap_or(""),
            &supervisor_model_name,
        ]);
        let mut state = RuntimeState {
            has_snapshot_override: snapshot_override,
            review_pending: task.review_pending,
            supervisor_model_name,
            reviewer_model_name,
            ..Default::default()
        };
        if snapshot_override {
            state.status = task.last_snapshot.status.clone();
            state.supervision_status = task.last_snapshot.supervision_status.clone();
            state.supervision_phase = if task.review_pending {
                "reviewing".into()
            } else {
                task.last_snapshot.supervision_status.clone()
            };
            state.issue_code = task.last_snapshot.supervision_issue.clone();
            state.error = match task.last_snapshot.status.as_str() {
                "canceled" => "delegation task canceled".into(),
                "timed_out" => "delegation task timed out".into(),
                "failed" => "delegation task failed".into(),
                _ => String::new(),
            };
            state.updated_at = task.last_snapshot.updated_at;
            state.finished_at = task.last_snapshot.finished_at;
        }
        state
    }

    /// Go `settleCurrentTask`: the terminal worker is accepted as-is.
    fn settle_task<E: Effects>(&mut self, effects: &mut E, logical_id: &str) {
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        let review_cancel = task.review_cancel.take();
        task.review_pending = false;
        task.review_sequence = 0;
        task.deferred_worker_event = None;
        task.completed = true;
        if task.last_snapshot.supervision_status.is_empty() {
            task.last_snapshot.supervision_status =
                supervision_status_from_task_status(&task.last_snapshot.status).to_owned();
        }
        if let Some(cancel) = review_cancel {
            cancel();
        }
        self.remember_task_runtime_state(effects, logical_id);
    }

    /// The shared terminal bookkeeping of Go `markTaskFailed` and
    /// `markTaskAbandoned`.
    fn mark_task_terminal<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        code: &str,
        reason: &str,
        circuit_open: bool,
        abandoned: bool,
    ) {
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        if task.canceled || task.completed {
            return;
        }
        let review_cancel = task.review_cancel.take();
        task.review_pending = false;
        task.review_sequence = 0;
        task.deferred_worker_event = None;
        task.completed = true;
        task.last_snapshot.status = if abandoned {
            "canceled".into()
        } else {
            "failed".into()
        };
        task.last_snapshot.supervision_status = if abandoned {
            "canceled".into()
        } else if circuit_open {
            "circuit_open".into()
        } else {
            "failed".into()
        };
        let default_reason = if abandoned {
            "stale supervised event ignored"
        } else {
            "supervision failed"
        };
        let workspace_hint = task.contract.workspace_hint.clone();
        let safe_reason =
            sanitize_text(&first_non_empty(&[reason, default_reason]), &workspace_hint);
        task.last_snapshot.error = truncate_text("Supervisor reason", &safe_reason, 512);
        let now = OffsetDateTime::now_utc();
        if task.last_snapshot.finished_at.is_none() {
            task.last_snapshot.finished_at = Some(now);
        }
        if task.last_issue.is_none() || !code.is_empty() || !reason.trim().is_empty() {
            task.last_issue = Some(Issue {
                code: code.to_owned(),
                summary: task.last_snapshot.error.clone(),
                tool_signature: String::new(),
                changed_files: Vec::new(),
                round: task.round,
                step: 0,
                detected_at: now,
            });
        }
        let current_task_id = task.current_task_id.trim().to_owned();
        let attempt_ids = task.attempt_ids();
        if let Some(cancel) = review_cancel {
            cancel();
        }
        for attempt_id in &attempt_ids {
            effects.cancel_if_active(attempt_id);
            if attempt_id != &current_task_id {
                effects.forget_runtime_state(attempt_id);
            }
        }
        self.remember_task_runtime_state(effects, logical_id);
    }

    /// Go `markTaskFailed`.
    fn mark_task_failed<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        code: &str,
        reason: &str,
        circuit_open: bool,
    ) {
        self.mark_task_terminal(effects, logical_id, code, reason, circuit_open, false);
    }

    /// Go `markTaskAbandoned`.
    fn mark_task_abandoned<E: Effects>(
        &mut self,
        effects: &mut E,
        logical_id: &str,
        code: &str,
        reason: &str,
    ) {
        self.mark_task_terminal(effects, logical_id, code, reason, false, true);
    }

    /// Go `cancelTasks`: the whole batch stops, every live task canceled.
    pub fn cancel_tasks<E: Effects>(&mut self, effects: &mut E) {
        let logical_ids: Vec<String> = self.tasks.keys().cloned().collect();
        for logical_id in &logical_ids {
            self.cancel_task_inner(effects, logical_id);
        }
    }

    /// Go `cancelTask` by attempt or logical id; true when something live
    /// was canceled.
    pub fn cancel_task<E: Effects>(&mut self, effects: &mut E, task_id: &str) -> bool {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return false;
        }
        let logical_id = self
            .tasks
            .values()
            .find(|task| task.owns_attempt(task_id))
            .map(|task| task.logical_id.clone());
        let Some(logical_id) = logical_id else {
            return false;
        };
        let live = self
            .tasks
            .get(&logical_id)
            .map(|task| !task.canceled && (!task.completed || task.review_pending))
            .unwrap_or(false);
        if !live {
            return false;
        }
        self.cancel_task_inner(effects, &logical_id);
        true
    }

    /// The shared cancellation body of Go `cancelTask`/`cancelTasks`.
    fn cancel_task_inner<E: Effects>(&mut self, effects: &mut E, logical_id: &str) {
        let Some(task) = self.tasks.get_mut(logical_id) else {
            return;
        };
        if task.canceled || (task.completed && !task.review_pending) {
            return;
        }
        task.canceled = true;
        task.completed = true;
        task.review_pending = false;
        task.review_sequence = 0;
        task.deferred_worker_event = None;
        let review_cancel = task.review_cancel.take();
        task.last_snapshot.status = "canceled".into();
        task.last_snapshot.supervision_status = "canceled".into();
        task.last_snapshot.error = "supervised task canceled".into();
        let now = OffsetDateTime::now_utc();
        task.last_snapshot.updated_at = Some(now);
        task.last_snapshot.finished_at = Some(now);
        let attempt_ids = task.attempt_ids();
        let current_task_id = task.current_task_id.trim().to_owned();
        if let Some(cancel) = review_cancel {
            cancel();
        }
        for attempt_id in &attempt_ids {
            if attempt_id != &current_task_id {
                effects.forget_runtime_state(attempt_id);
            }
        }
        self.remember_task_runtime_state(effects, logical_id);
        for attempt_id in &attempt_ids {
            effects.cancel_if_active(attempt_id);
        }
    }

    /// Go `collectResult`: the batch as one aggregate payload.
    pub fn collect_result(&self) -> AggregateResult {
        use crate::delegation_aggregate::WorkerResult;
        let mut result = AggregateResult {
            aggregate_id: self.id.clone(),
            tasks: self.submission_errors.clone(),
            ..Default::default()
        };
        let total_workers = self.tasks.len() + result.tasks.len();
        let output_limit = (48 * 1024_usize).checked_div(total_workers).unwrap_or(0);
        let mut tasks: Vec<&TaskState> = self.tasks.values().collect();
        tasks.sort_by(|a, b| a.logical_id.cmp(&b.logical_id));
        for task in tasks {
            let snapshot = &task.last_snapshot;
            let output = if output_limit >= 128 {
                truncate_text("Task", &task.last_result.output, output_limit)
            } else {
                String::new()
            };
            let workspace_hint = task.contract.workspace_hint.as_str();
            let worker_error = sanitize_text(
                &first_non_empty(&[&snapshot.error, &task.last_result.error]),
                workspace_hint,
            );
            let supervision_reason = sanitize_text(
                &first_non_empty(&[
                    &snapshot.error,
                    &issue_summary(task.last_issue.as_ref().map(|issue| issue.summary.as_str())),
                ]),
                workspace_hint,
            );
            result.tasks.push(WorkerResult {
                task_id: task.current_task_id.trim().to_owned(),
                model_id: snapshot.model_id.trim().to_owned(),
                model_group_id: snapshot.model_group_id.trim().to_owned(),
                execution_mode: snapshot.execution_mode.trim().to_owned(),
                status: snapshot.status.clone(),
                duration_ms: duration_ms(snapshot.started_at, snapshot.finished_at),
                output,
                error: truncate_text("Task error", &worker_error, 2048),
                tool_call_count: snapshot.tool_call_count,
                supervision_status: first_non_empty(&[&snapshot.supervision_status, "completed"]),
                supervision_round: task.round,
                correction_count: task.corrections,
                retry_count: task.retries,
                reassign_count: task.reassignments,
                escalated: task.escalated,
                supervision_issue_code: issue_code_or_default(
                    task.last_issue.as_ref().map(|issue| issue.code.as_str()),
                    "",
                )
                .to_owned(),
                supervision_reason: truncate_text("Supervisor reason", &supervision_reason, 512),
            });
        }
        for worker in &result.tasks {
            match worker.status.as_str() {
                "completed" => result.succeeded += 1,
                "canceled" | "timed_out" => result.canceled += 1,
                _ => result.failed += 1,
            }
        }
        result.status = if result.tasks.is_empty() {
            "failed"
        } else if result.succeeded == result.tasks.len() {
            "completed"
        } else if result.succeeded > 0 {
            "partial_success"
        } else if result.canceled == result.tasks.len() {
            "canceled"
        } else {
            "failed"
        }
        .into();
        result
    }

    /// Go `finish`: deliver the aggregate payload to the parent stream; a
    /// delivery failure fails the stream itself.
    pub fn finish<E: Effects>(&mut self, effects: &mut E) {
        if !effects.parent_current() {
            return;
        }
        let payload = self.collect_result().to_json();
        if let Err(error) = effects.deliver(&payload) {
            effects.fail_stream(&error);
        }
    }
}

/// How a submission failed (Go's error cases of `submitAttempt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// The task itself was already canceled or completed.
    Canceled,
    /// The parent provider loop moved on.
    Interrupted,
    /// The scheduler refused the submission.
    Failed(String),
}

impl SubmitOutcome {
    pub fn message(&self) -> &str {
        match self {
            SubmitOutcome::Canceled => "supervised task canceled",
            SubmitOutcome::Interrupted => "provider loop interrupted",
            SubmitOutcome::Failed(message) => message.as_str(),
        }
    }
}

/// Go `normalizeDelegationDecision`: a decision's kind lowercased and
/// trimmed; anything unknown keeps its text for the caller to reject.
fn normalize_decision(mut decision: Decision) -> Decision {
    decision.kind = decision.kind.trim().to_lowercase();
    decision
}

/// Go `delegation.NormalizeExecutionMode` (the small subset the supervisor
/// passes through).
fn normalize_execution_mode(value: &str) -> String {
    crate::delegation_runtime::normalize_execution_mode(value).to_owned()
}

/// Go `delegatedDuration`.
fn duration_ms(started: Option<OffsetDateTime>, finished: Option<OffsetDateTime>) -> i64 {
    let (Some(started), Some(finished)) = (started, finished) else {
        return 0;
    };
    (finished - started).whole_milliseconds() as i64
}
