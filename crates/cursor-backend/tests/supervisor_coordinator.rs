//! The coordinator end to end: real scheduler, scripted workers, scripted
//! reviews, recording stream — the whole supervision pipeline wired the way
//! production wires it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::delegation_runtime::RuntimeConfig;
use cursor_backend::delegation_scheduler::{
    Cancel, Config as SchedulerConfig, Executor, Request as SchedulerRequest, Scheduler, TaskResult,
};
use cursor_backend::loop_detector::Checkpoint;
use cursor_backend::supervisor_aggregate::{ReviewJob, WorkerRequest};
use cursor_backend::supervisor_coordinator::{
    Coordinator, ExecRef, ReviewOutcome, Reviewer, StreamOps,
};
use cursor_backend::supervisor_decision::Decision;

struct TestStream {
    current: Mutex<bool>,
    delivered: Mutex<Vec<(String, String)>>,
    failures: Mutex<Vec<String>>,
}

impl TestStream {
    fn new() -> Arc<Self> {
        Arc::new(TestStream {
            current: Mutex::new(true),
            delivered: Mutex::new(Vec::new()),
            failures: Mutex::new(Vec::new()),
        })
    }
}

impl StreamOps for TestStream {
    fn parent_exec_current(&self, _exec_id: &str) -> bool {
        *self.current.lock().unwrap()
    }

    fn deliver(
        &self,
        aggregate_id: &str,
        _exec_id: &str,
        _tool_call_id: &str,
        _provider_pass: i64,
        payload: String,
    ) -> Result<(), String> {
        self.delivered
            .lock()
            .unwrap()
            .push((aggregate_id.to_owned(), payload));
        Ok(())
    }

    fn fail_stream(&self, error: &str) {
        self.failures.lock().unwrap().push(error.to_owned());
    }
}

struct ScriptedReviewer {
    script: Mutex<VecDeque<ReviewOutcome>>,
    jobs: Mutex<Vec<ReviewJob>>,
}

impl ScriptedReviewer {
    fn new(script: Vec<ReviewOutcome>) -> Arc<Self> {
        Arc::new(ScriptedReviewer {
            script: Mutex::new(script.into()),
            jobs: Mutex::new(Vec::new()),
        })
    }

    fn captured(&self) -> Vec<ReviewJob> {
        self.jobs.lock().unwrap().clone()
    }
}

impl Reviewer for ScriptedReviewer {
    fn review<'a>(
        &'a self,
        job: ReviewJob,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ReviewOutcome> + Send + 'a>> {
        self.jobs.lock().unwrap().push(job);
        let outcome = self.script.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok(Decision {
                kind: "accept".into(),
                reason: "script default".into(),
                summary: String::new(),
            })
        });
        Box::pin(async move { outcome })
    }
}

fn decision(kind: &str) -> ReviewOutcome {
    Ok(Decision {
        kind: kind.into(),
        reason: format!("scripted {kind}"),
        summary: String::new(),
    })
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

fn exec_ref() -> ExecRef {
    ExecRef {
        exec_id: "agg-1".into(),
        tool_call_id: "tool-call-1".into(),
        provider_pass: 1,
    }
}

/// Waits until the condition holds, advancing virtual time between polls.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn scheduler_with(executor: Executor<WorkerRequest>) -> Scheduler<WorkerRequest> {
    Scheduler::new(SchedulerConfig::default(), executor)
}

/// An executor whose workers finish immediately with output.
fn instant_workers() -> Executor<WorkerRequest> {
    Arc::new(
        |_cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move {
                TaskResult {
                    output: format!("output of {}", request.id),
                    error: None,
                    tool_call_count: 1,
                    ..Default::default()
                }
            })
        },
    )
}

#[tokio::test(start_paused = true)]
async fn a_batch_of_quiet_workers_completes_and_delivers() {
    let scheduler = scheduler_with(instant_workers());
    let reviewer = ScriptedReviewer::new(vec![decision("accept"), decision("accept")]);
    let coordinator = Coordinator::new(scheduler, reviewer.clone());
    let stream = TestStream::new();

    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1"), worker("w2")],
            config(),
        )
        .unwrap();
    assert_eq!(coordinator.active_count(), 1);

    until("the aggregate payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;

    assert_eq!(
        coordinator.active_count(),
        0,
        "the finished aggregate unregisters"
    );
    let delivered = stream.delivered.lock().unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].0, "agg-1");
    let payload: serde_json::Value = serde_json::from_str(&delivered[0].1).unwrap();
    assert_eq!(payload["status"], "completed");
    assert_eq!(payload["succeeded"], 2);
    let outputs: Vec<&str> = payload["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|task| task["output"].as_str())
        .collect();
    assert!(outputs.iter().any(|output| output.contains("w1")));
    assert!(outputs.iter().any(|output| output.contains("w2")));
    // Every terminal worker was reviewed exactly once.
    assert_eq!(reviewer.captured().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_looping_worker_is_corrected_and_the_second_attempt_is_accepted() {
    // The worker publishes the same tool action over and over; the repeated
    // action detector sends it to review. Publishing goes through the
    // scheduler handle itself, so the executor is built after it.
    let scheduler_cell: Arc<Mutex<Option<Scheduler<WorkerRequest>>>> = Arc::new(Mutex::new(None));
    let cell = scheduler_cell.clone();
    let executor: Executor<WorkerRequest> = Arc::new(
        move |cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            let cell = cell.clone();
            Box::pin(async move {
                let scheduler = cell.lock().unwrap().clone().unwrap();
                let task_id = request.id.clone();
                let first_round = !task_id.contains("-r");
                if first_round {
                    // Round one loops on the same action until the watchdog
                    // notices; round two just finishes.
                    for step in 1..=4u8 {
                        let published = scheduler.publish_checkpoint(
                            &task_id,
                            Checkpoint {
                                aggregate_id: "agg-1".into(),
                                task_id: task_id.clone(),
                                round: 1,
                                phase: "running".into(),
                                step: i64::from(step),
                                recent_tool_names: vec!["Read".into()],
                                progress_summary: "reading the same file again".into(),
                                effective_progress_at: Some(time::OffsetDateTime::now_utc()),
                                ..Default::default()
                            },
                        );
                        if !published {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                }
                // Stay alive until the supervision machinery retires the attempt
                // or the work would genuinely be done.
                tokio::select! {
                    _ = cancel_cancelled(cancel) => {}
                    _ = tokio::time::sleep(Duration::from_millis(400)) => {}
                }
                TaskResult {
                    output: format!("output of {task_id}"),
                    error: None,
                    tool_call_count: 1,
                    ..Default::default()
                }
            })
        },
    );
    async fn cancel_cancelled(mut cancel: Cancel) {
        cancel.cancelled().await;
    }

    let scheduler = scheduler_with(executor);
    *scheduler_cell.lock().unwrap() = Some(scheduler.clone());
    let reviewer = ScriptedReviewer::new(vec![decision("correct"), decision("accept")]);
    let coordinator = Coordinator::new(scheduler, reviewer.clone());
    let stream = TestStream::new();

    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(),
        )
        .unwrap();

    until("the correction's review", || {
        !reviewer.captured().is_empty()
    })
    .await;
    let first = reviewer.captured()[0].clone();
    assert_eq!(first.identity.task_id, "w1");
    assert!(
        first
            .issue
            .as_ref()
            .is_some_and(|issue| issue.code == "repeated_action"),
        "the looping worker is flagged: {:?}",
        first.issue.map(|issue| issue.code)
    );

    until("the aggregate payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;

    let delivered = stream.delivered.lock().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&delivered[0].1).unwrap();
    let task = &payload["tasks"][0];
    assert_eq!(task["correction_count"], 1, "the correction was spent");
    assert_eq!(
        task["supervision_round"], 2,
        "the accepted attempt is round two"
    );
    assert_eq!(task["status"], "completed");
    assert_eq!(
        reviewer.captured().len(),
        2,
        "round one corrected, round two accepted"
    );
    assert_eq!(reviewer.captured()[1].identity.task_id, "w1-r2");
}

#[tokio::test(start_paused = true)]
async fn canceling_the_coordinator_stops_the_batch_without_a_payload() {
    let scheduler = scheduler_with(instant_workers());
    let reviewer = ScriptedReviewer::new(vec![]);
    let coordinator = Coordinator::new(scheduler, reviewer);
    let stream = TestStream::new();

    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(),
        )
        .unwrap();
    coordinator.close();

    until("the aggregate to drain", || coordinator.active_count() == 0).await;
    assert!(
        stream.delivered.lock().unwrap().is_empty(),
        "a canceled batch delivers nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn a_second_start_with_the_same_id_is_rejected() {
    let scheduler = scheduler_with(instant_workers());
    let reviewer = ScriptedReviewer::new(vec![]);
    let coordinator = Coordinator::new(scheduler.clone(), reviewer);
    let stream = TestStream::new();

    // The scheduler must not yet hold a terminal aggregate; suspend the
    // worker so the first aggregate stays open.
    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(),
        )
        .unwrap();
    let duplicate = coordinator.start(
        stream,
        exec_ref(),
        WorkerRequest::default(),
        vec![worker("w3")],
        config(),
    );
    assert!(
        duplicate.is_err(),
        "the same aggregate id cannot register twice"
    );
    assert!(duplicate.unwrap_err().contains("already exists"));
}

#[tokio::test(start_paused = true)]
async fn cancel_task_cancels_the_one_attempt_and_reports_exactly() {
    // Slow workers stay live long enough for the probe to land mid-flight.
    let slow: Executor<WorkerRequest> = Arc::new(
        |_cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(900)).await;
                TaskResult {
                    output: format!("output of {}", request.id),
                    error: None,
                    tool_call_count: 1,
                    ..Default::default()
                }
            })
        },
    );
    let scheduler = scheduler_with(slow);
    // The canceled worker never reaches review; the surviving one is accepted.
    let reviewer = ScriptedReviewer::new(vec![decision("accept")]);
    let coordinator = Coordinator::new(scheduler, reviewer);
    let stream = TestStream::new();

    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1"), worker("w2")],
            config(),
        )
        .unwrap();

    // Let the dispatch land, then cancel one worker by its first-round id.
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(5)).await;
    tokio::task::yield_now().await;

    assert!(
        !coordinator.cancel_task("no-such-task").await,
        "an unknown task id is a miss"
    );
    assert!(
        coordinator.cancel_task("w1").await,
        "the live attempt is found and canceled"
    );

    until("the aggregate payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;

    let delivered = stream.delivered.lock().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&delivered[0].1).unwrap();
    let tasks = payload["tasks"].as_array().unwrap();
    let by_id: std::collections::HashMap<&str, &serde_json::Value> = tasks
        .iter()
        .filter_map(|task| task["task_id"].as_str().map(|id| (id, task)))
        .collect();
    assert_eq!(by_id["w1"]["status"], "canceled", "the canceled worker");
    assert_eq!(by_id["w2"]["status"], "completed", "the surviving worker");
}
