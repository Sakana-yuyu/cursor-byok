//! A batch of delegated workers: submitting, canceling, waiting, and the
//! registry and fallback state around it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cursor_backend::delegation_batch::*;
use cursor_backend::delegation_scheduler::{
    Cancel, Config, Executor, Request, Scheduler, TaskResult,
};
use tokio::sync::Notify;

fn request(id: &str) -> Request<()> {
    Request {
        id: id.into(),
        ..Request::default()
    }
}

fn meta(model: &str) -> WorkerMeta {
    WorkerMeta {
        model_id: model.into(),
        model_group_id: "g".into(),
        execution_mode: "local".into(),
    }
}

/// Fails the task whose id is "bad", finishes the rest.
fn executor() -> Executor<()> {
    Arc::new(|_cancel, request| {
        Box::pin(async move {
            if request.id == "bad" {
                TaskResult {
                    error: Some("it broke".into()),
                    ..Default::default()
                }
            } else {
                TaskResult {
                    output: format!("did {}", request.id),
                    tool_call_count: 3,
                    ..Default::default()
                }
            }
        })
    })
}

fn gated(gate: Arc<Notify>) -> Executor<()> {
    Arc::new(move |mut cancel: Cancel, _| {
        let gate = gate.clone();
        Box::pin(async move {
            tokio::select! {
                _ = gate.notified() => {}
                _ = cancel.cancelled() => {}
            }
            TaskResult::default()
        })
    })
}

#[tokio::test(start_paused = true)]
async fn a_batch_waits_for_its_workers_and_reports_them() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let batch = Batch::new(" ag ", scheduler);
    assert_eq!(batch.id(), "ag");
    assert!(batch.submit_worker(request("a"), meta("m1")));
    assert!(batch.submit_worker(request("bad"), meta("m2")));
    let startup = batch.finish_startup();
    assert!(startup.startup_done && !startup.canceled);
    assert_eq!(startup.worker_ids, ["a", "bad"]);
    let Outcome::Done(result) = batch.wait(&startup).await else {
        panic!("not done")
    };
    assert_eq!(result.status, "partial_success");
    assert_eq!((result.succeeded, result.failed), (1, 1));
    assert_eq!(result.error, "it broke");
    let a = &result.tasks[0];
    assert_eq!(
        (a.task_id.as_str(), a.model_id.as_str(), a.status.as_str()),
        ("a", "m1", "completed")
    );
    assert_eq!(
        (
            a.output.as_str(),
            a.tool_call_count,
            a.execution_mode.as_str()
        ),
        ("did a", 3, "local")
    );
    assert_eq!(result.tasks[1].status, "failed");
}

#[tokio::test(start_paused = true)]
async fn a_rejected_worker_is_kept_as_a_failure_and_the_rest_go_on() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let batch = Batch::new("ag", scheduler);
    assert!(batch.submit_worker(request("a"), meta("m1")));
    // The same id again is refused by the scheduler.
    assert!(batch.submit_worker(request("a"), meta("m2")));
    assert!(batch.submit_worker(request("b"), meta("m3")));
    let startup = batch.finish_startup();
    assert_eq!(startup.worker_ids, ["a", "b"]);
    assert_eq!(startup.submission_errors.len(), 1);
    let rejected = &startup.submission_errors[0];
    assert_eq!(
        (
            rejected.task_id.as_str(),
            rejected.model_id.as_str(),
            rejected.status.as_str()
        ),
        ("a", "m2", "failed")
    );
    assert!(rejected.error.contains("already exists"));
    let Outcome::Done(result) = batch.wait(&startup).await else {
        panic!("not done")
    };
    // Rejections are listed first, and count as failures.
    assert_eq!(result.tasks[0].model_id, "m2");
    assert_eq!(result.status, "partial_success");
    assert_eq!((result.succeeded, result.failed), (2, 1));
}

#[tokio::test(start_paused = true)]
async fn a_batch_that_never_finished_starting_is_dropped() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let batch = Batch::new("ag", scheduler);
    batch.submit_worker(request("a"), meta("m"));
    let early = Startup {
        worker_ids: vec!["a".into()],
        ..Default::default()
    };
    assert_eq!(batch.wait(&early).await, Outcome::Dropped);
}

#[tokio::test(start_paused = true)]
async fn canceling_stops_the_workers_and_refuses_more() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(Config::default(), gated(gate));
    let batch = Batch::new("ag", scheduler.clone());
    batch.submit_worker(request("a"), meta("m"));
    batch.submit_worker(request("b"), meta("m"));
    let startup = batch.finish_startup();
    let waiter = {
        let batch = batch.clone();
        let startup = startup.clone();
        tokio::spawn(async move { batch.wait(&startup).await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!batch.is_canceled());
    batch.cancel_tasks();
    assert!(batch.is_canceled());
    assert_eq!(waiter.await.unwrap(), Outcome::Dropped);
    assert_eq!(scheduler.snapshot("a").unwrap().status.name(), "canceled");
    assert_eq!(scheduler.snapshot("b").unwrap().status.name(), "canceled");
    assert!(!batch.submit_worker(request("c"), meta("m")));
    assert!(scheduler.snapshot("c").is_none());
}

#[tokio::test(start_paused = true)]
async fn a_batch_canceled_before_waiting_cancels_its_tasks_and_is_dropped() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(Config::default(), gated(gate));
    let batch = Batch::new("ag", scheduler.clone());
    batch.submit_worker(request("a"), meta("m"));
    batch.cancel_tasks();
    let startup = batch.finish_startup();
    assert!(startup.canceled);
    assert_eq!(batch.wait(&startup).await, Outcome::Dropped);
}

#[tokio::test(start_paused = true)]
async fn a_lost_scheduler_fails_the_wait() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let batch = Batch::new("ag", scheduler);
    // The worker id was never submitted, so the scheduler cannot find it.
    let startup = Startup {
        worker_ids: vec!["ghost".into()],
        startup_done: true,
        ..Default::default()
    };
    match batch.wait(&startup).await {
        Outcome::Failed(message) => {
            assert!(
                message.starts_with("delegation aggregate \"ag\" wait failed:"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_batch_with_only_rejections_is_reported_without_waiting() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let batch = Batch::new("ag", scheduler.clone());
    scheduler.close();
    batch.submit_worker(request("a"), meta("m"));
    let startup = batch.finish_startup();
    assert!(startup.worker_ids.is_empty());
    let Outcome::Done(result) = batch.wait(&startup).await else {
        panic!("not done")
    };
    assert_eq!(result.status, "failed");
    assert!(result.error.contains("closed"));
}

#[tokio::test(start_paused = true)]
async fn the_registry_keeps_one_batch_per_id() {
    let scheduler = Scheduler::new(Config::default(), executor());
    let registry = Registry::default();
    let first = Batch::new("ag", scheduler.clone());
    registry.register(first.clone()).unwrap();
    let second = Batch::new("ag", scheduler.clone());
    let error = registry.register(second.clone()).unwrap_err();
    assert_eq!(error, "delegation aggregate \"ag\" already exists");
    assert_eq!(registry.len(), 1);
    // Removing a batch that is not the registered one leaves it.
    registry.remove(&second);
    assert_eq!(registry.len(), 1);
    assert!(registry.cancel(" ag "));
    assert!(first.is_canceled());
    assert!(!second.is_canceled());
    assert!(!registry.cancel("other"));
    registry.remove(&first);
    assert!(registry.is_empty());
}

#[test]
fn bubble_failures_start_a_cooldown() {
    let fallback = BubbleFallback::default();
    let now = Instant::now();
    assert!(!fallback.active(now));
    fallback.mark(now);
    assert!(fallback.active(now + Duration::from_secs(15 * 60 - 1)));
    assert!(!fallback.active(now + Duration::from_secs(15 * 60)));
}

#[test]
fn only_a_bubble_timeout_counts_as_a_bubble_failure() {
    assert!(is_bubble_creation_timeout(Some(
        "x: Timeout waiting for bubble creation"
    )));
    assert!(!is_bubble_creation_timeout(Some("other failure")));
    assert!(!is_bubble_creation_timeout(Some(
        "Timeout waiting for something else"
    )));
    assert!(!is_bubble_creation_timeout(None));
}

#[test]
fn writing_workers_need_write_access() {
    assert_eq!(executor_capabilities(true), ["read_workspace"]);
    assert_eq!(
        executor_capabilities(false),
        ["read_workspace", "write_workspace"]
    );
}

#[test]
fn the_startup_line_names_the_task() {
    assert_eq!(
        startup_delta_text(r#"{"description":" Find it "}"#),
        "任务已启动：Find it"
    );
    assert_eq!(
        startup_delta_text(r#"{"description":" "}"#),
        "任务已启动：委派任务"
    );
    assert_eq!(startup_delta_text("nonsense"), "任务已启动：委派任务");
    assert_eq!(
        startup_delta_text(r#"{"description":5}"#),
        "任务已启动：委派任务"
    );
}

#[test]
fn a_cancellation_is_spent_by_the_next_pass() {
    let mut gate = StreamGate::default();
    assert!(!gate.startup_canceled_for(1));
    gate.cancel_startup(2);
    assert!(gate.startup_canceled_for(1));
    assert!(gate.startup_canceled_for(2));
    // A newer pass starts fresh, and the cancellation is gone for good.
    assert!(!gate.startup_canceled_for(3));
    assert!(!gate.startup_canceled_for(1));
    assert_eq!(gate.canceled_provider_pass, 0);
    // The latest pass of several cancellations wins.
    gate.cancel_startup(5);
    gate.cancel_startup(4);
    assert_eq!(gate.canceled_provider_pass, 5);
    // An ended stream never starts anything.
    let mut ended = StreamGate {
        ended: true,
        ..Default::default()
    };
    assert!(ended.startup_canceled_for(9));
}
