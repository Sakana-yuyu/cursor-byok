//! The delegated task scheduler: slots, queueing, endings and waiting.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cursor_backend::delegation_scheduler::{
    Cancel, Config, Executor, Request, Scheduler, Status, TaskResult,
};
use tokio::sync::Notify;

fn request(id: &str) -> Request<()> {
    Request {
        id: id.into(),
        ..Request::default()
    }
}

fn quick() -> Executor<()> {
    Arc::new(|_cancel, request| {
        Box::pin(async move {
            TaskResult {
                output: format!("done {}", request.id),
                error: None,
                tool_call_count: 2,
                ..Default::default()
            }
        })
    })
}

fn gated(gate: Arc<Notify>, running: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) -> Executor<()> {
    Arc::new(move |mut cancel: Cancel, _request| {
        let gate = gate.clone();
        let running = running.clone();
        let peak = peak.clone();
        Box::pin(async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::select! {
                _ = gate.notified() => {}
                _ = cancel.cancelled() => {}
            }
            running.fetch_sub(1, Ordering::SeqCst);
            TaskResult::default()
        })
    })
}

async fn ids(scheduler: &Scheduler<()>, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| scheduler.submit(request(name)).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_task_runs_and_completes() {
    let scheduler = Scheduler::new(Config::default(), quick());
    let id = scheduler.submit(request(" a ")).unwrap();
    assert_eq!(id, "a");
    scheduler
        .wait_for_terminal(std::slice::from_ref(&id))
        .await
        .unwrap();
    let snapshot = scheduler.snapshot("a").unwrap();
    assert_eq!(snapshot.status, Status::Completed);
    assert_eq!(snapshot.output, "done a");
    assert_eq!(snapshot.tool_call_count, 2);
    assert_eq!(snapshot.event_type, "completed");
    assert!(snapshot.event_id.starts_with("delegation-event-"));
    assert!(snapshot.started_at.is_some() && snapshot.finished_at.is_some());
    assert_eq!(scheduler.result("a").unwrap().output, "done a");
    let generated = scheduler.submit(request("")).unwrap();
    assert_eq!(generated, "delegated-1");
}

#[tokio::test(start_paused = true)]
async fn only_as_many_run_as_there_are_slots() {
    let gate = Arc::new(Notify::new());
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let scheduler = Scheduler::new(
        Config {
            max_concurrency: 2,
            ..Config::default()
        },
        gated(gate.clone(), running.clone(), peak.clone()),
    );
    let all = ids(&scheduler, &["a", "b", "c", "d"]).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(running.load(Ordering::SeqCst), 2);
    let statuses: Vec<Status> = all
        .iter()
        .map(|id| scheduler.snapshot(id).unwrap().status)
        .collect();
    assert_eq!(statuses.iter().filter(|s| **s == Status::Queued).count(), 2);
    for _ in 0..4 {
        gate.notify_one();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    scheduler.wait_for_terminal(&all).await.unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn the_queue_has_a_limit_and_names_are_unique() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(
        Config {
            max_concurrency: 1,
            ..Config::default()
        },
        gated(gate, Arc::default(), Arc::default()),
    );
    ids(&scheduler, &["a", "b", "c", "d"]).await;
    let full = scheduler.submit(request("e")).unwrap_err();
    assert_eq!(
        full,
        "delegation scheduler queue is full: 4 pending tasks (limit 4); reduce batch size or wait for running tasks to finish"
    );
    assert_eq!(
        scheduler.submit(request("a")).unwrap_err(),
        "delegated task \"a\" already exists"
    );
}

#[tokio::test(start_paused = true)]
async fn canceling_one_task_leaves_the_others() {
    let gate = Arc::new(Notify::new());
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let scheduler = Scheduler::new(
        Config {
            max_concurrency: 1,
            ..Config::default()
        },
        gated(gate.clone(), running.clone(), peak),
    );
    let all = ids(&scheduler, &["a", "b"]).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    scheduler.cancel("b").unwrap();
    assert_eq!(scheduler.snapshot("b").unwrap().status, Status::Canceled);
    assert_eq!(scheduler.snapshot("a").unwrap().status, Status::Running);
    assert!(scheduler.cancel_if_active("a"));
    assert!(!scheduler.cancel_if_active("a"));
    assert!(!scheduler.cancel_if_active("missing"));
    scheduler.cancel("a").unwrap();
    assert_eq!(
        scheduler.cancel("missing").unwrap_err(),
        "delegated task \"missing\" not found"
    );
    scheduler.wait_for_terminal(&all).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    // The executor saw the signal and let go of its slot.
    assert_eq!(running.load(Ordering::SeqCst), 0);
    let next = scheduler.submit(request("c")).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(scheduler.snapshot(&next).unwrap().status, Status::Running);
}

#[tokio::test(start_paused = true)]
async fn a_task_that_runs_too_long_times_out() {
    let gate = Arc::new(Notify::new());
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let scheduler = Scheduler::new(Config::default(), gated(gate, running.clone(), peak));
    let mut slow = request("slow");
    slow.timeout = Duration::from_secs(30);
    scheduler.submit(slow).unwrap();
    scheduler.wait_for_terminal(&["slow".into()]).await.unwrap();
    let snapshot = scheduler.snapshot("slow").unwrap();
    assert_eq!(snapshot.status, Status::TimedOut);
    assert_eq!(snapshot.error, "context deadline exceeded");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(running.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_task_that_waits_too_long_for_a_slot_times_out() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(
        Config {
            max_concurrency: 1,
            ..Config::default()
        },
        gated(gate, Arc::default(), Arc::default()),
    );
    scheduler.submit(request("first")).unwrap();
    let mut waiting = request("waiting");
    waiting.queue_timeout = Duration::from_secs(20);
    scheduler.submit(waiting).unwrap();
    scheduler
        .wait_for_terminal(&["waiting".into()])
        .await
        .unwrap();
    let snapshot = scheduler.snapshot("waiting").unwrap();
    assert_eq!(snapshot.status, Status::TimedOut);
    assert!(snapshot.started_at.is_none());
    assert_eq!(scheduler.snapshot("first").unwrap().status, Status::Running);
}

#[tokio::test(start_paused = true)]
async fn a_failure_is_reported_without_secrets_and_a_panic_is_a_failure() {
    let executor: Executor<()> = Arc::new(|_cancel, request| {
        Box::pin(async move {
            if request.id == "panics" {
                panic!("oops");
            }
            TaskResult {
                error: Some("boom 12345 password=hunter2".into()),
                ..TaskResult::default()
            }
        })
    });
    let scheduler = Scheduler::new(Config::default(), executor);
    let all = ids(&scheduler, &["fails", "panics"]).await;
    scheduler.wait_for_terminal(&all).await.unwrap();
    let failed = scheduler.snapshot("fails").unwrap();
    assert_eq!(failed.status, Status::Failed);
    assert_eq!(failed.error, "boom <n> password=<redacted>");
    let panicked = scheduler.snapshot("panics").unwrap();
    assert_eq!(panicked.status, Status::Failed);
    assert_eq!(panicked.error, "executor panicked");
}

#[tokio::test(start_paused = true)]
async fn a_task_without_progress_times_out_unless_it_shows_some() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(
        Config::default(),
        gated(gate, Arc::default(), Arc::default()),
    );
    scheduler.submit(request("steady")).unwrap();
    scheduler.submit(request("stuck")).unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(scheduler.mark_effective_progress("steady"));
    }
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert_eq!(
        scheduler.snapshot("stuck").unwrap().status,
        Status::TimedOut
    );
    assert!(
        scheduler
            .snapshot("stuck")
            .unwrap()
            .error
            .contains("无有效进展超时：连续 5m0s")
    );
    assert_eq!(
        scheduler.snapshot("steady").unwrap().status,
        Status::Running
    );
    assert!(!scheduler.mark_effective_progress("stuck"));
    assert!(!scheduler.mark_effective_progress("missing"));
}

#[tokio::test(start_paused = true)]
async fn waiting_for_an_update_returns_a_newer_snapshot() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(
        Config::default(),
        gated(gate.clone(), Arc::default(), Arc::default()),
    );
    scheduler.submit(request("a")).unwrap();
    let first = scheduler.wait_for_task_update("a", 0).await.unwrap();
    assert!(first.sequence > 0);
    let waiter = {
        let scheduler = scheduler.clone();
        let after = scheduler.snapshot("a").unwrap().sequence;
        tokio::spawn(async move { scheduler.wait_for_task_update("a", after).await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    gate.notify_one();
    let next = waiter.await.unwrap().unwrap();
    assert!(next.sequence > first.sequence);
    assert_eq!(
        scheduler.wait_for_task_update("zz", 0).await.unwrap_err(),
        "delegated task \"zz\" not found"
    );
    assert_eq!(
        scheduler.wait_for_task_update(" ", 0).await.unwrap_err(),
        "delegation wait task id is required"
    );
    assert_eq!(
        scheduler.wait_for_terminal(&[]).await.unwrap_err(),
        "delegation wait task ids are required"
    );
    assert_eq!(
        scheduler
            .wait_for_terminal(&[" ".into()])
            .await
            .unwrap_err(),
        "delegation wait task ids must not be blank"
    );
}

#[tokio::test(start_paused = true)]
async fn old_finished_tasks_are_dropped_past_the_retention_limit() {
    let scheduler = Scheduler::new(
        Config {
            retention_limit: 2,
            ..Config::default()
        },
        quick(),
    );
    scheduler.reserve_retention_margin(0);
    let first = ids(&scheduler, &["c", "a", "b"]).await;
    let order: Vec<String> = scheduler.snapshots().into_iter().map(|s| s.id).collect();
    assert_eq!(order, ["a", "b", "c"]);
    scheduler.wait_for_terminal(&first).await.unwrap();
    assert_eq!(scheduler.snapshots().len(), 3);
    tokio::time::sleep(Duration::from_secs(11 * 60)).await;
    scheduler.submit(request("d")).unwrap();
    let kept: Vec<String> = scheduler.snapshots().into_iter().map(|s| s.id).collect();
    assert!(kept.contains(&"d".to_string()));
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(!kept.contains(&"a".to_string()));
    scheduler.reserve_retention_margin(10);
    scheduler.close();
}

#[tokio::test(start_paused = true)]
async fn closing_cancels_everything_and_refuses_more() {
    let gate = Arc::new(Notify::new());
    let scheduler = Scheduler::new(
        Config {
            max_concurrency: 1,
            ..Config::default()
        },
        gated(gate, Arc::default(), Arc::default()),
    );
    let all = ids(&scheduler, &["a", "b"]).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    scheduler.close();
    scheduler.close();
    scheduler.wait_for_terminal(&all).await.unwrap();
    for id in &all {
        assert_eq!(scheduler.snapshot(id).unwrap().status, Status::Canceled);
    }
    assert_eq!(
        scheduler.submit(request("c")).unwrap_err(),
        "delegation scheduler is closed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_reserved_margin_keeps_old_tasks() {
    let scheduler = Scheduler::new(
        Config {
            retention_limit: 1,
            ..Config::default()
        },
        quick(),
    );
    scheduler.reserve_retention_margin(10);
    let first = ids(&scheduler, &["a", "b", "c"]).await;
    scheduler.wait_for_terminal(&first).await.unwrap();
    tokio::time::sleep(Duration::from_secs(11 * 60)).await;
    scheduler.submit(request("d")).unwrap();
    assert_eq!(scheduler.snapshots().len(), 4);
}

mod checkpoints {
    use cursor_backend::delegation_scheduler::{Config, Request, Scheduler};
    use cursor_backend::loop_detector::Checkpoint;
    use cursor_backend::supervisor_helpers::WorkerContract;
    use std::sync::Arc;
    use tokio::sync::Notify;

    use super::{gated, request};

    fn contract(task_id: &str) -> WorkerContract {
        WorkerContract {
            aggregate_id: "agg-1".into(),
            task_id: task_id.into(),
            round: 1,
            goal: String::new(),
            scope: String::new(),
            role: String::new(),
            allowed_tools: vec![],
            expected_output: String::new(),
            done_criteria: vec![],
            max_corrections: 2,
            max_retries: 1,
            max_rounds: 8,
            checkpoint_interval: std::time::Duration::from_millis(1500),
            timeout: std::time::Duration::ZERO,
            failure_policy: String::new(),
            workspace_hint: String::new(),
        }
    }

    fn checkpoint(task_id: &str) -> Checkpoint {
        Checkpoint {
            aggregate_id: "agg-1".into(),
            task_id: task_id.into(),
            phase: "running".into(),
            progress_summary: "halfway".into(),
            ..Default::default()
        }
    }

    fn supervised(id: &str) -> Request<()> {
        Request {
            id: id.into(),
            contract: Some(contract(id)),
            ..Request::default()
        }
    }

    fn running_scheduler() -> (Scheduler<()>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        let scheduler = Scheduler::new(
            Config::default(),
            gated(gate.clone(), Default::default(), Default::default()),
        );
        (scheduler, gate)
    }

    #[tokio::test(start_paused = true)]
    async fn a_checkpoint_lands_on_the_snapshot_with_the_supervision_fields() {
        let (scheduler, _gate) = running_scheduler();
        scheduler.submit(supervised("w1")).unwrap();

        assert!(scheduler.publish_checkpoint("w1", checkpoint("w1")));

        let snapshot = scheduler.snapshot("w1").unwrap();
        let published = snapshot
            .checkpoint
            .expect("the checkpoint rides the snapshot");
        assert_eq!(published.phase, "running");
        assert_eq!(published.progress_summary, "halfway");
        assert_eq!(published.round, 1, "the round defaults from the contract");
        assert_eq!(snapshot.supervision_status, "running");
        assert_eq!(snapshot.supervision_round, 1);
        assert_eq!(snapshot.progress_summary, "halfway");
        assert_eq!(snapshot.counters.checkpoints, 1);
        assert_eq!(
            snapshot.event_type, "running",
            "the phase becomes the event type"
        );
        assert_eq!(
            published.event_sequence, snapshot.sequence,
            "the checkpoint is stamped with its publish sequence"
        );
        assert!(published.effective_progress_at.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn checkpoints_failing_validation_are_rejected() {
        let (scheduler, _gate) = running_scheduler();
        scheduler.submit(supervised("w1")).unwrap();
        scheduler.submit(request("plain")).unwrap();

        // The task id in the checkpoint must match the task it is posted to.
        assert!(!scheduler.publish_checkpoint("w1", checkpoint("other")));
        // Unsupervised tasks take no checkpoints.
        assert!(!scheduler.publish_checkpoint("plain", checkpoint("plain")));
        // The aggregate must match the contract's.
        let mut wrong_aggregate = checkpoint("w1");
        wrong_aggregate.aggregate_id = "agg-2".into();
        assert!(!scheduler.publish_checkpoint("w1", wrong_aggregate));
        // A round other than the contract's is stale.
        let mut wrong_round = checkpoint("w1");
        wrong_round.round = 7;
        assert!(!scheduler.publish_checkpoint("w1", wrong_round));
        // Unknown tasks take nothing.
        assert!(!scheduler.publish_checkpoint("missing", checkpoint("missing")));

        assert!(
            scheduler.snapshot("w1").unwrap().checkpoint.is_none(),
            "nothing invalid was published"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_effective_progress_clock_only_moves_with_real_changes() {
        let (scheduler, _gate) = running_scheduler();
        scheduler.submit(supervised("w1")).unwrap();

        assert!(scheduler.publish_checkpoint("w1", checkpoint("w1")));
        let first = scheduler
            .snapshot("w1")
            .unwrap()
            .checkpoint
            .unwrap()
            .effective_progress_at
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        // The identical heartbeat checkpoint changes nothing: the effective
        // progress time stays where it was.
        assert!(scheduler.publish_checkpoint("w1", checkpoint("w1")));
        let repeated = scheduler
            .snapshot("w1")
            .unwrap()
            .checkpoint
            .unwrap()
            .effective_progress_at
            .unwrap();
        assert_eq!(repeated, first, "a repeat is not progress");

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let mut moved = checkpoint("w1");
        moved.progress_summary = "further along".into();
        assert!(scheduler.publish_checkpoint("w1", moved));
        let advanced = scheduler
            .snapshot("w1")
            .unwrap()
            .checkpoint
            .unwrap()
            .effective_progress_at
            .unwrap();
        assert!(advanced > first, "a real change advances the clock");
    }

    #[tokio::test(start_paused = true)]
    async fn a_terminal_task_stops_accepting_checkpoints() {
        let gate = Arc::new(Notify::new());
        let scheduler = Scheduler::new(
            Config::default(),
            gated(gate.clone(), Default::default(), Default::default()),
        );
        scheduler.submit(supervised("w1")).unwrap();
        assert!(scheduler.publish_checkpoint("w1", checkpoint("w1")));

        gate.notify_waiters();
        scheduler
            .wait_for_terminal(&["w1".to_owned()])
            .await
            .unwrap();

        assert!(
            !scheduler.publish_checkpoint("w1", checkpoint("w1")),
            "the finished worker is done checkpointing"
        );
    }
}
