//! The aggregate state machine against a scripted outside world.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cursor_backend::delegation_runtime::RuntimeConfig;
use cursor_backend::loop_detector::Checkpoint;
use cursor_backend::supervisor_aggregate::*;
use cursor_backend::supervisor_decision::Decision;
use time::OffsetDateTime;

#[derive(Default)]
struct World {
    parent_current: bool,
    submitted: Vec<WorkerRequest>,
    submit_error: Option<String>,
    waits: Vec<Identity>,
    reviews: Vec<ReviewJob>,
    canceled: Vec<String>,
    remembered: Vec<(String, RuntimeState)>,
    forgotten: Vec<String>,
    delivered: Vec<String>,
    stream_failures: Vec<String>,
    snapshots: BTreeMap<String, Snap>,
    results: BTreeMap<String, Result>,
}

struct FakeEffects {
    world: Arc<Mutex<World>>,
}

impl FakeEffects {
    fn new() -> (Self, Arc<Mutex<World>>) {
        let world = Arc::new(Mutex::new(World {
            parent_current: true,
            ..Default::default()
        }));
        (
            FakeEffects {
                world: world.clone(),
            },
            world,
        )
    }
}

impl Effects for FakeEffects {
    fn parent_current(&mut self) -> bool {
        self.world.lock().unwrap().parent_current
    }

    fn submit(&mut self, request: &WorkerRequest) -> std::result::Result<(), String> {
        let mut world = self.world.lock().unwrap();
        world.submitted.push(request.clone());
        match world.submit_error.clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn start_wait(&mut self, identity: &Identity, _checkpoint_interval: std::time::Duration) {
        self.world.lock().unwrap().waits.push(identity.clone());
    }

    fn start_review(&mut self, job: ReviewJob) -> Option<CancelReview> {
        self.world.lock().unwrap().reviews.push(job);
        Some(Box::new(|| {}))
    }

    fn snapshot(&mut self, task_id: &str) -> Option<Snap> {
        self.world.lock().unwrap().snapshots.get(task_id).cloned()
    }

    fn result(&mut self, task_id: &str) -> Option<Result> {
        self.world.lock().unwrap().results.get(task_id).cloned()
    }

    fn cancel_if_active(&mut self, task_id: &str) {
        self.world.lock().unwrap().canceled.push(task_id.to_owned());
    }

    fn remember_runtime_state(&mut self, task_id: &str, state: RuntimeState) {
        self.world
            .lock()
            .unwrap()
            .remembered
            .push((task_id.to_owned(), state));
    }

    fn forget_runtime_state(&mut self, task_id: &str) {
        self.world
            .lock()
            .unwrap()
            .forgotten
            .push(task_id.to_owned());
    }

    fn deliver(&mut self, payload: &str) -> std::result::Result<(), String> {
        self.world
            .lock()
            .unwrap()
            .delivered
            .push(payload.to_owned());
        Ok(())
    }

    fn fail_stream(&mut self, error: &str) {
        self.world
            .lock()
            .unwrap()
            .stream_failures
            .push(error.to_owned());
    }
}

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_corrections: 2,
        max_retries: 1,
        max_rounds: 8,
        allow_reassign: true,
        allow_escalate: true,
        supervisor_model_id: "supervisor-model".into(),
        ..Default::default()
    }
}

fn worker(id: &str) -> WorkerRequest {
    WorkerRequest {
        id: id.into(),
        prompt: format!("do {id}"),
        description: format!("worker {id}"),
        model_id: "worker-model".into(),
        ..Default::default()
    }
}

fn aggregate(workers: Vec<WorkerRequest>) -> Aggregate {
    Aggregate::new(
        "agg-1",
        WorkerRequest {
            model_id: "base-model".into(),
            ..Default::default()
        },
        workers,
        config(),
        1,
    )
}

fn identity(task_id: &str, round: i64) -> Identity {
    Identity {
        aggregate_id: "agg-1".into(),
        logical_id: task_id.split("-r").next().unwrap_or(task_id).into(),
        task_id: task_id.into(),
        parent_exec: "agg-1".into(),
        provider_pass: 1,
        round,
    }
}

fn progress_checkpoint(sequence: u64) -> Checkpoint {
    Checkpoint {
        round: 1,
        phase: "running".into(),
        step: 3,
        recent_tool_names: vec!["Read".into()],
        changed_file_summaries: vec![],
        progress_summary: "making progress".into(),
        // Deterministic and strictly increasing with the sequence, within
        // milliseconds of now so the no-progress window never elapses.
        effective_progress_at: Some(
            OffsetDateTime::now_utc() - time::Duration::milliseconds(100 - sequence as i64),
        ),
        event_sequence: sequence,
        ..Default::default()
    }
}

fn checkpoint_event(task_id: &str, round: i64, checkpoint: Checkpoint, sequence: u64) -> Event {
    Event {
        kind: Some(EventKind::WorkerCheckpoint),
        identity: identity(task_id, round),
        snapshot: Snap {
            id: task_id.into(),
            parent_exec_id: "agg-1".into(),
            status: "running".into(),
            supervision_round: round,
            sequence,
            checkpoint: Some(checkpoint),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn terminal_event(task_id: &str, round: i64, status: &str, sequence: u64) -> Event {
    Event {
        kind: Some(EventKind::WorkerTerminal),
        identity: identity(task_id, round),
        snapshot: Snap {
            id: task_id.into(),
            parent_exec_id: "agg-1".into(),
            status: status.into(),
            supervision_round: round,
            sequence,
            finished_at: Some(OffsetDateTime::now_utc()),
            ..Default::default()
        },
        result: Result {
            output: "the work product".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn review_result(task_id: &str, round: i64, kind: &str) -> Event {
    Event {
        kind: Some(EventKind::ReviewResult),
        identity: identity(task_id, round),
        decision: Decision {
            kind: kind.into(),
            reason: format!("review says {kind}"),
            summary: String::new(),
        },
        ..Default::default()
    }
}

#[test]
fn a_quiet_checkpoint_is_bookkeeping_not_a_review() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(
        &mut effects,
        checkpoint_event("w1", 1, progress_checkpoint(1), 5),
    );

    let world = world.lock().unwrap();
    assert!(world.reviews.is_empty(), "no issue means no review pass");
    assert_eq!(world.remembered.len(), 1, "the state is still remembered");
    let task = &aggregate.tasks["w1"];
    assert!(!task.review_pending);
    assert_eq!(task.last_snapshot.sequence, 5);
}

/// Repeated identical tool calls are the reliable mid-flight issue: enough
/// checkpoints in a row reporting the same tool action cross the repeated
/// action threshold. Sequences keep climbing across calls.
fn repeat_read_checkpoints(
    aggregate: &mut Aggregate,
    effects: &mut impl Effects,
    from: u64,
    to: u64,
) {
    for index in from..=to {
        let checkpoint = progress_checkpoint(index);
        aggregate.handle_event(effects, checkpoint_event("w1", 1, checkpoint, index * 10));
    }
}

#[test]
fn repeated_actions_in_a_row_start_a_review() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    repeat_read_checkpoints(&mut aggregate, &mut effects, 1, 2);
    assert!(
        world.lock().unwrap().reviews.is_empty(),
        "two repeats are below the threshold"
    );

    repeat_read_checkpoints(&mut aggregate, &mut effects, 3, 4);
    // The third trailing repeat in a row trips the detector; the exact
    // checkpoint it lands on depends on the signature bookkeeping, but a
    // review must be pending now.
    let task = &aggregate.tasks["w1"];
    assert!(task.review_pending, "the review is pending");
    assert_eq!(
        task.last_issue.as_ref().map(|issue| issue.code.as_str()),
        Some("repeated_action")
    );
    let world = world.lock().unwrap();
    assert_eq!(world.reviews.len(), 1);
    let job = &world.reviews[0];
    assert_eq!(job.identity.task_id, "w1");
    assert_eq!(job.model_id, "supervisor-model");
    assert!(job.allowed.contains(&"continue".to_owned()));
    assert!(job.allowed.contains(&"correct".to_owned()));
}

#[test]
fn a_checkpoint_while_the_review_runs_is_deferred() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    repeat_read_checkpoints(&mut aggregate, &mut effects, 1, 3);
    assert_eq!(
        world.lock().unwrap().reviews.len(),
        1,
        "the review is running"
    );

    let mut newer = progress_checkpoint(4);
    newer.recent_tool_names = vec!["Write".into()];
    aggregate.handle_event(&mut effects, checkpoint_event("w1", 1, newer, 40));

    let world = world.lock().unwrap();
    assert_eq!(
        world.reviews.len(),
        1,
        "no second review while one is pending"
    );
    let task = &aggregate.tasks["w1"];
    assert!(
        task.deferred_worker_event.is_some(),
        "the newer checkpoint waits"
    );
}

#[test]
fn an_accepted_terminal_worker_is_settled() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, _world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "completed", 7));
    assert!(
        aggregate.tasks["w1"].review_pending,
        "terminals always review"
    );

    aggregate.handle_event(&mut effects, review_result("w1", 1, "accept"));

    let task = &aggregate.tasks["w1"];
    assert!(task.completed, "the accepted worker is settled");
    assert!(!task.review_pending);
    assert_eq!(
        task.last_snapshot.status, "completed",
        "the worker's own terminal status survives"
    );
}

#[test]
fn a_correction_submits_the_next_round_and_retires_the_old_attempt() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    aggregate.handle_event(&mut effects, review_result("w1", 1, "correct"));

    let task = &aggregate.tasks["w1"];
    assert_eq!(task.round, 2, "the round advanced");
    assert_eq!(task.corrections, 1);
    assert_eq!(task.current_task_id, "w1-r2");
    let world = world.lock().unwrap();
    assert_eq!(world.canceled, vec!["w1"], "the old attempt is retired");
    assert_eq!(
        world.submitted.len(),
        1,
        "the followup attempt was submitted"
    );
    let followup = &world.submitted[0];
    assert_eq!(followup.id, "w1-r2");
    assert_eq!(followup.runtime_supervision_round, 2);
    assert_eq!(followup.runtime_correction_count, 1);
    assert!(
        followup
            .prompt
            .contains("Supervisor correction:\nreview says correct"),
        "the guidance joins the prompt: {}",
        followup.prompt
    );
    assert_eq!(world.waits.len(), 1, "the new attempt is watched");
}

#[test]
fn the_correction_limit_fails_the_task_circuit_open() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, _world) = FakeEffects::new();

    for round in 1..=2 {
        let task_id = if round == 1 {
            "w1".to_owned()
        } else {
            format!("w1-r{round}")
        };
        aggregate.handle_event(
            &mut effects,
            terminal_event(&task_id, round, "failed", round as u64 * 10),
        );
        aggregate.handle_event(&mut effects, review_result(&task_id, round, "correct"));
    }
    assert_eq!(
        aggregate.tasks["w1"].corrections, 2,
        "both corrections spent"
    );

    aggregate.handle_event(&mut effects, terminal_event("w1-r3", 3, "failed", 30));
    aggregate.handle_event(&mut effects, review_result("w1-r3", 3, "correct"));

    let task = &aggregate.tasks["w1"];
    assert!(task.completed, "the task is over");
    assert_eq!(task.last_snapshot.status, "failed");
    assert_eq!(
        task.last_snapshot.supervision_status, "circuit_open",
        "the correction limit opens the circuit"
    );
    assert_eq!(
        task.last_issue.as_ref().map(|issue| issue.code.as_str()),
        Some("correction_limit")
    );
}

#[test]
fn a_continue_after_a_failed_terminal_is_a_retry() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    aggregate.handle_event(&mut effects, review_result("w1", 1, "continue"));

    let task = &aggregate.tasks["w1"];
    assert_eq!(task.retries, 1, "continue-after-terminal spends a retry");
    assert_eq!(task.round, 2);
    assert!(world.lock().unwrap().submitted.len() == 1);
}

#[test]
fn a_stale_event_for_an_old_round_is_noise() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    aggregate.handle_event(&mut effects, review_result("w1", 1, "correct"));
    assert_eq!(aggregate.tasks["w1"].round, 2);
    let reviews_before = world.lock().unwrap().reviews.len();

    // A terminal for round 1 arrives late; the task is on round 2 now.
    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "completed", 12));

    assert_eq!(
        world.lock().unwrap().reviews.len(),
        reviews_before,
        "the stale terminal triggers no review"
    );
}

#[test]
fn an_escalation_can_only_be_spent_once() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    aggregate.handle_event(&mut effects, review_result("w1", 1, "escalate"));

    let task = &aggregate.tasks["w1"];
    assert!(
        task.escalated && task.escalation_used,
        "the escalation is spent"
    );
    let submitted = world.lock().unwrap().submitted.clone();
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0].model_id, "supervisor-model",
        "the escalation model is the reviewer's"
    );

    aggregate.handle_event(&mut effects, terminal_event("w1-r2", 2, "failed", 9));
    aggregate.handle_event(&mut effects, review_result("w1-r2", 2, "escalate"));

    let task = &aggregate.tasks["w1"];
    assert!(task.completed, "a second escalation is refused");
    assert_eq!(task.last_snapshot.status, "failed");
    assert!(
        task.last_snapshot.error.contains("escalation already used"),
        "the refusal says why: {}",
        task.last_snapshot.error
    );
}

#[test]
fn canceling_the_batch_retires_every_attempt() {
    let mut aggregate = aggregate(vec![worker("w1"), worker("w2")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.dispatch_initial_workers(&mut effects);
    assert_eq!(world.lock().unwrap().submitted.len(), 2);

    aggregate.cancel_tasks(&mut effects);

    let world = world.lock().unwrap();
    assert!(world.canceled.contains(&"w1".to_owned()));
    assert!(world.canceled.contains(&"w2".to_owned()));
    for task in aggregate.tasks.values() {
        assert!(task.canceled && task.completed);
        assert_eq!(task.last_snapshot.supervision_status, "canceled");
    }
}

#[test]
fn the_aggregate_payload_carries_the_supervision_metadata() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    aggregate.handle_event(&mut effects, review_result("w1", 1, "correct"));
    aggregate.handle_event(&mut effects, terminal_event("w1-r2", 2, "completed", 9));
    aggregate.handle_event(&mut effects, review_result("w1-r2", 2, "accept"));

    assert!(aggregate.all_tasks_completed(), "the batch is done");
    aggregate.finish(&mut effects);

    let world = world.lock().unwrap();
    assert_eq!(world.delivered.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&world.delivered[0]).unwrap();
    assert_eq!(payload["status"], "completed");
    assert_eq!(payload["succeeded"], 1);
    let task = &payload["tasks"][0];
    assert_eq!(task["task_id"], "w1-r2");
    assert_eq!(task["supervision_round"], 2);
    assert_eq!(task["correction_count"], 1);
    assert_eq!(task["output"], "the work product");
}

#[test]
fn a_deferred_terminal_is_replayed_when_the_review_completes() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    repeat_read_checkpoints(&mut aggregate, &mut effects, 1, 3);
    assert_eq!(
        world.lock().unwrap().reviews.len(),
        1,
        "the review is running"
    );

    // The worker finishes while the review is still running.
    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "completed", 90));
    assert!(
        aggregate.tasks["w1"].deferred_worker_event.is_some(),
        "the terminal waits behind the review"
    );

    // The stale review verdict comes back: it is dropped and the deferred
    // terminal is replayed instead — which starts a fresh review.
    aggregate.handle_event(&mut effects, review_result("w1", 1, "correct"));

    let world = world.lock().unwrap();
    assert_eq!(
        world.reviews.len(),
        2,
        "the deferred terminal gets its own review"
    );
    assert_eq!(world.reviews[1].snapshot.status, "completed");
}

#[test]
fn a_failed_submission_rolls_the_round_back() {
    let mut aggregate = aggregate(vec![worker("w1")]);
    let (mut effects, world) = FakeEffects::new();

    aggregate.handle_event(&mut effects, terminal_event("w1", 1, "failed", 7));
    world.lock().unwrap().submit_error = Some("scheduler is full".into());
    aggregate.handle_event(&mut effects, review_result("w1", 1, "correct"));

    let task = &aggregate.tasks["w1"];
    assert_eq!(task.round, 1, "the round rolls back");
    assert_eq!(task.corrections, 0, "the correction is unspent");
    assert_eq!(task.current_task_id, "w1");
    assert!(task.completed, "the task fails terminally");
    assert_eq!(task.last_snapshot.status, "failed");
    assert!(
        task.last_snapshot.error.contains("scheduler is full"),
        "the scheduler's reason is kept: {}",
        task.last_snapshot.error
    );
}

#[test]
fn review_failures_degrade_by_strictness_and_terminality() {
    let lenient_terminal = degraded_decision(false, true, "out of credit");
    assert_eq!(
        lenient_terminal.kind, "accept",
        "a terminal worker's result is preserved"
    );
    let lenient_running = degraded_decision(false, false, "out of credit");
    assert_eq!(lenient_running.kind, "continue");
    let strict = degraded_decision(true, true, "out of credit");
    assert_eq!(strict.kind, "circuit_open");
    assert_eq!(strict.reason, "out of credit");
}

#[test]
fn rewrite_worker_model_swaps_only_the_model_key() {
    let args = br#"{"model":"old","other":1}"#;
    let rewritten = rewrite_worker_model(args, "new-model");
    let value: serde_json::Value = serde_json::from_slice(&rewritten).unwrap();
    assert_eq!(value["model"], "new-model");
    assert_eq!(value["other"], 1);
    let garbage = rewrite_worker_model(b"not json", "new-model");
    assert_eq!(garbage, b"not json");
}

#[test]
fn issue_detection_fires_on_trailing_repeated_actions() {
    use cursor_backend::loop_detector;
    let repeated = || loop_detector::Input {
        contract: None,
        current: Checkpoint::default(),
        previous: None,
        tool_signature: String::new(),
        recent_tool_signatures: vec!["read".into(), "read".into(), "read".into()],
        changed_files: vec![],
        error_text: String::new(),
        previous_error_text: String::new(),
        output_summary: String::new(),
        previous_output_summary: String::new(),
        result_metadata: BTreeMap::new(),
        previous_result_metadata: BTreeMap::new(),
        claimed_completion: false,
        now: OffsetDateTime::now_utc(),
    };
    let issue = loop_detector::detect_checkpoint_issue(repeated());
    assert_eq!(
        issue.as_ref().map(|issue| issue.code.as_str()),
        Some("repeated_action")
    );
    let mut two = repeated();
    two.recent_tool_signatures.truncate(2);
    assert!(
        loop_detector::detect_checkpoint_issue(two).is_none(),
        "two trailing repeats stay below the threshold"
    );
}
