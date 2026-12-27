//! The multitask coordinator end to end: real scheduler, scripted workers,
//! a recording stream — both the unsupervised batch path and the supervised
//! selection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::delegation_multitask::{Multitask, StreamSink};
use cursor_backend::delegation_runtime::RuntimeConfig;
use cursor_backend::delegation_scheduler::{
    Cancel, Config as SchedulerConfig, Executor, Request as SchedulerRequest, Scheduler, TaskResult,
};
use cursor_backend::supervisor_aggregate::{ReviewJob, WorkerRequest};
use cursor_backend::supervisor_coordinator::{
    Coordinator as Supervisor, ExecRef, ReviewOutcome, Reviewer,
};
use cursor_backend::supervisor_decision::Decision;

struct TestStream {
    canceled: Mutex<bool>,
    current: Mutex<bool>,
    delivered: Mutex<Vec<(String, String)>>,
    failures: Mutex<Vec<String>>,
}

impl TestStream {
    fn new() -> Arc<Self> {
        Arc::new(TestStream {
            canceled: Mutex::new(false),
            current: Mutex::new(true),
            delivered: Mutex::new(Vec::new()),
            failures: Mutex::new(Vec::new()),
        })
    }
}

impl StreamSink for TestStream {
    fn startup_canceled(&self, _provider_pass: i64) -> bool {
        *self.canceled.lock().unwrap()
    }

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

struct AcceptReviewer;

impl Reviewer for AcceptReviewer {
    fn review<'a>(
        &'a self,
        _job: ReviewJob,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ReviewOutcome> + Send + 'a>> {
        Box::pin(async {
            Ok(Decision {
                kind: "accept".into(),
                reason: "fine".into(),
                summary: String::new(),
            })
        })
    }
}

fn executor() -> Executor<WorkerRequest> {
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

fn worker(id: &str) -> WorkerRequest {
    WorkerRequest {
        id: id.into(),
        prompt: format!("do {id}"),
        description: format!("worker {id}"),
        model_id: "worker-model".into(),
        ..Default::default()
    }
}

fn config(supervision: bool) -> RuntimeConfig {
    RuntimeConfig {
        enabled: true,
        supervision_enabled: supervision,
        supervisor_model_id: "supervisor-model".into(),
        max_corrections: 2,
        max_retries: 1,
        max_rounds: 8,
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

fn coordinator() -> Multitask {
    let scheduler = Scheduler::new(SchedulerConfig::default(), executor());
    let supervisor = Supervisor::new(scheduler.clone(), Arc::new(AcceptReviewer));
    Multitask::new(scheduler, supervisor)
}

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

#[tokio::test(start_paused = true)]
async fn an_unsupervised_batch_delivers_its_payload() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    let started = coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1"), worker("w2")],
            config(false),
        )
        .unwrap();
    assert!(started, "two workers is a batch worth running");

    until("the batch payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;

    assert_eq!(
        coordinator.active_batch_count(),
        0,
        "the finished batch unregisters"
    );
    let delivered = stream.delivered.lock().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&delivered[0].1).unwrap();
    assert_eq!(payload["status"], "completed");
    assert_eq!(payload["succeeded"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_supervised_batch_goes_through_review() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(true),
        )
        .unwrap();
    assert_eq!(
        coordinator.supervisor().active_count(),
        1,
        "the supervisor owns the aggregate"
    );
    assert_eq!(
        coordinator.active_batch_count(),
        0,
        "no plain batch is registered for a supervised run"
    );

    until("the aggregate payload", || {
        !stream.delivered.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(coordinator.supervisor().active_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn nothing_to_run_is_not_started() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    let started = coordinator
        .start(
            stream,
            exec_ref(),
            WorkerRequest::default(),
            vec![],
            config(false),
        )
        .unwrap();
    assert!(!started);
}

#[tokio::test(start_paused = true)]
async fn a_canceled_startup_is_an_error_before_any_work() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    *stream.canceled.lock().unwrap() = true;
    let result = coordinator.start(
        stream.clone(),
        exec_ref(),
        WorkerRequest::default(),
        vec![worker("w1")],
        config(false),
    );
    let error = result.expect_err("a canceled startup cannot run");
    assert!(error.contains("startup canceled"), "got: {error}");
    assert!(stream.delivered.lock().unwrap().is_empty());
    assert_eq!(coordinator.active_batch_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn canceling_the_aggregate_mid_flight_delivers_nothing() {
    let slow: Executor<WorkerRequest> =
        Arc::new(|cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move {
                let mut cancel = cancel;
                tokio::select! {
                    _ = cancel.cancelled() => TaskResult {
                        output: String::new(),
                        error: Some("canceled".into()),
                        tool_call_count: 0,
                        ..Default::default()
                    },
                    _ = tokio::time::sleep(Duration::from_secs(30)) => TaskResult {
                        output: format!("output of {}", request.id),
                        error: None,
                        tool_call_count: 1,
                        ..Default::default()
                    },
                }
            })
        });
    let scheduler = Scheduler::new(SchedulerConfig::default(), slow);
    let supervisor = Supervisor::new(scheduler.clone(), Arc::new(AcceptReviewer));
    let coordinator = Multitask::new(scheduler, supervisor);
    let stream = TestStream::new();

    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(false),
        )
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(5)).await;
    tokio::task::yield_now().await;
    assert_eq!(coordinator.active_batch_count(), 1);

    coordinator.cancel_aggregate("agg-1");

    until("the batch to drain", || {
        coordinator.active_batch_count() == 0
    })
    .await;
    assert!(
        stream.delivered.lock().unwrap().is_empty(),
        "a canceled batch delivers nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn strict_supervision_without_a_model_is_an_error() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    let mut cfg = config(true);
    cfg.supervisor_model_id = String::new();
    cfg.strict_unavailable = true;
    let result = coordinator.start(
        stream,
        exec_ref(),
        WorkerRequest::default(),
        vec![worker("w1")],
        cfg,
    );
    let error = result.expect_err("strict mode refuses to run unsupervised");
    assert!(error.contains("supervisor model"), "got: {error}");
}

#[tokio::test(start_paused = true)]
async fn lenient_supervision_without_a_model_falls_back_to_plain_batch() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    let mut cfg = config(true);
    cfg.supervisor_model_id = String::new();
    let started = coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            cfg,
        )
        .unwrap();
    assert!(started, "lenient mode runs the batch without supervision");
    assert_eq!(coordinator.supervisor().active_count(), 0);
    assert_eq!(coordinator.active_batch_count(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_task_falls_through_to_the_scheduler() {
    let slow: Executor<WorkerRequest> =
        Arc::new(|cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move {
                let mut cancel = cancel;
                tokio::select! {
                    _ = cancel.cancelled() => TaskResult {
                        output: String::new(),
                        error: Some("canceled".into()),
                        tool_call_count: 0,
                        ..Default::default()
                    },
                    _ = tokio::time::sleep(Duration::from_secs(30)) => TaskResult {
                        output: format!("output of {}", request.id),
                        error: None,
                        tool_call_count: 1,
                        ..Default::default()
                    },
                }
            })
        });
    let scheduler = Scheduler::new(SchedulerConfig::default(), slow);
    let supervisor = Supervisor::new(scheduler.clone(), Arc::new(AcceptReviewer));
    let coordinator = Multitask::new(scheduler.clone(), supervisor);
    let stream = TestStream::new();

    coordinator
        .start(
            stream,
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(false),
        )
        .unwrap();
    tokio::task::yield_now().await;

    assert!(
        !coordinator.cancel_task("no-such-task").await,
        "an unknown id is a miss"
    );
    assert!(
        coordinator.cancel_task("w1").await,
        "the scheduler-owned worker is canceled"
    );
}

#[tokio::test(start_paused = true)]
async fn closing_the_coordinator_stops_everything() {
    let coordinator = coordinator();
    let stream = TestStream::new();
    coordinator
        .start(
            stream.clone(),
            exec_ref(),
            WorkerRequest::default(),
            vec![worker("w1")],
            config(false),
        )
        .unwrap();
    coordinator.close();

    until("the batch to drain", || {
        coordinator.active_batch_count() == 0
    })
    .await;
    let result = coordinator.start(
        stream,
        exec_ref(),
        WorkerRequest::default(),
        vec![worker("w2")],
        config(false),
    );
    assert!(result.is_err(), "a closed coordinator starts nothing");
}
