//! The worker execution dispatch (Go `executeWorker`): the mode switch,
//! the bubble-fallback cooldown, and the auto chain's wiring.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::delegation_batch::BubbleFallback;
use cursor_backend::delegation_execute::{ModeExecutors, mode_dispatching_executor};
use cursor_backend::delegation_scheduler::{Cancel, Request, TaskResult};
use cursor_backend::executor_registry::{
    Execute, ProbeResult, Registration, Registry, probe_state,
};
use cursor_backend::supervisor_aggregate::WorkerRequest;
use cursor_backend::supervisor_coordinator::BoxFuture;

fn scripted(tag: &str, error: Option<&str>) -> Execute {
    let tag = tag.to_owned();
    let error = error.map(str::to_owned);
    Arc::new(move |_cancel: Cancel, _request: Request<WorkerRequest>| {
        let tag = tag.clone();
        let error = error.clone();
        Box::pin(async move {
            TaskResult {
                output: tag,
                error,
                ..Default::default()
            }
        }) as BoxFuture<'static, TaskResult>
    })
}

fn recording(tag: &str, error: Option<&str>, calls: Arc<Mutex<Vec<String>>>) -> Execute {
    let tag = tag.to_owned();
    let error = error.map(str::to_owned);
    Arc::new(move |_cancel: Cancel, _request: Request<WorkerRequest>| {
        calls.lock().unwrap().push(tag.clone());
        let tag = tag.clone();
        let error = error.clone();
        Box::pin(async move {
            TaskResult {
                output: tag,
                error,
                ..Default::default()
            }
        }) as BoxFuture<'static, TaskResult>
    })
}

fn request(mode: &str) -> Request<WorkerRequest> {
    Request {
        id: "t1".into(),
        data: WorkerRequest {
            execution_mode: mode.into(),
            ..Default::default()
        },
        queue_timeout: Duration::from_secs(1),
        ..Default::default()
    }
}

fn executors(cursor: Execute, local: Execute) -> Arc<ModeExecutors> {
    Arc::new(ModeExecutors {
        cursor,
        local,
        registry: Registry::default(),
        bubble_fallback: Arc::new(BubbleFallback::default()),
        failover_limit: Arc::new(|| 3),
    })
}

#[tokio::test]
async fn local_mode_runs_the_local_executor() {
    let dispatch =
        mode_dispatching_executor(executors(scripted("cursor", None), scripted("local", None)));
    let result = dispatch(Cancel::detached(), request("local")).await;
    assert_eq!(result.output, "local");
}

#[tokio::test]
async fn cursor_mode_runs_the_cursor_executor_while_bubbles_work() {
    let dispatch =
        mode_dispatching_executor(executors(scripted("cursor", None), scripted("local", None)));
    let result = dispatch(Cancel::detached(), request("cursor")).await;
    assert_eq!(result.output, "cursor");
}

#[tokio::test]
async fn a_bubble_creation_timeout_falls_back_to_local_and_cools_down() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let executors = executors(
        recording(
            "cursor",
            Some("Timeout waiting for bubble creation"),
            calls.clone(),
        ),
        recording("local", None, calls.clone()),
    );
    let bubble = executors.bubble_fallback.clone();
    let dispatch = mode_dispatching_executor(executors);

    // The first cursor worker fails in dispatch and reruns locally.
    let result = dispatch(Cancel::detached(), request("cursor")).await;
    assert_eq!(result.output, "local");
    assert_eq!(
        calls.lock().unwrap().clone(),
        vec!["cursor".to_owned(), "local".to_owned()],
        "the failed dispatch is retried locally"
    );
    assert!(bubble.active(std::time::Instant::now()));

    // The second cursor worker does not even try the client during the
    // cooldown.
    calls.lock().unwrap().clear();
    let result = dispatch(Cancel::detached(), request("cursor")).await;
    assert_eq!(result.output, "local");
    assert_eq!(
        calls.lock().unwrap().clone(),
        vec!["local".to_owned()],
        "the cooldown skips the cursor attempt entirely"
    );
}

#[tokio::test]
async fn a_cursor_failure_that_is_not_the_bubble_stays_put() {
    let executors = executors(
        scripted("cursor", Some("some other failure")),
        scripted("local", None),
    );
    let bubble = executors.bubble_fallback.clone();
    let dispatch = mode_dispatching_executor(executors);
    let result = dispatch(Cancel::detached(), request("cursor")).await;
    assert_eq!(result.error.as_deref(), Some("some other failure"));
    assert!(
        !bubble.active(std::time::Instant::now()),
        "only the bubble creation timeout cools the mode down"
    );
}

fn auto_registration(id: &str, outcome_error: Option<&str>) -> Registration {
    let error = outcome_error.map(str::to_owned);
    let execute_id = id.to_owned();
    Registration {
        id: id.into(),
        display_name: String::new(),
        install_url: String::new(),
        enabled: true,
        priority: 0,
        capabilities: vec!["read_workspace".into(), "write_workspace".into()],
        probe: Arc::new(move || {
            Box::pin(async move {
                (
                    ProbeResult {
                        state: probe_state::READY.into(),
                        capabilities: vec!["read_workspace".into(), "write_workspace".into()],
                        ..Default::default()
                    },
                    None,
                )
            }) as BoxFuture<'static, (ProbeResult, Option<String>)>
        }),
        execute: Arc::new(move |_cancel: Cancel, _request: Request<WorkerRequest>| {
            let error = error.clone();
            let id = execute_id.clone();
            Box::pin(async move {
                let mut result = TaskResult {
                    output: format!("external {id}"),
                    error,
                    ..Default::default()
                };
                if result.error.is_some() {
                    result.output = String::new();
                    result.failure_class = "switchable".into();
                    result.retry_safe = true;
                }
                result
            }) as BoxFuture<'static, TaskResult>
        }),
    }
}

#[tokio::test]
async fn auto_mode_runs_the_failover_chain_with_the_local_fallback() {
    let registry = Registry::default();
    registry
        .register(auto_registration("ext-a", Some("flaky")))
        .unwrap();
    let executors = ModeExecutors {
        cursor: scripted("cursor", None),
        local: scripted("local", None),
        registry,
        bubble_fallback: Arc::new(BubbleFallback::default()),
        failover_limit: Arc::new(|| 3),
    };
    let dispatch = mode_dispatching_executor(Arc::new(executors));
    let result = dispatch(Cancel::detached(), request("auto")).await;
    // The external executor fails switchably; the local fallback ends it.
    assert_eq!(result.output, "local");
    assert_eq!(result.executor_id, "local-byok");
}

#[tokio::test]
async fn auto_mode_succeeds_on_a_working_external_executor() {
    let registry = Registry::default();
    registry.register(auto_registration("ext-a", None)).unwrap();
    let executors = ModeExecutors {
        cursor: scripted("cursor", None),
        local: scripted("local", None),
        registry,
        bubble_fallback: Arc::new(BubbleFallback::default()),
        failover_limit: Arc::new(|| 3),
    };
    let dispatch = mode_dispatching_executor(Arc::new(executors));
    let result = dispatch(Cancel::detached(), request("auto")).await;
    assert_eq!(result.output, "external ext-a");
}

#[tokio::test]
async fn a_readonly_worker_needs_only_read_capability() {
    // The registered executor can only read; a readonly worker may use it,
    // a writing one may not and falls to the fallback.
    let mut registration = auto_registration("reader", None);
    registration.capabilities = vec!["read_workspace".into()];
    registration.probe = Arc::new(move || {
        Box::pin(async move {
            (
                ProbeResult {
                    state: probe_state::READY.into(),
                    capabilities: vec!["read_workspace".into()],
                    ..Default::default()
                },
                None,
            )
        }) as BoxFuture<'static, (ProbeResult, Option<String>)>
    });
    let registry = Registry::default();
    registry.register(registration).unwrap();
    let executors = Arc::new(ModeExecutors {
        cursor: scripted("cursor", None),
        local: scripted("local", None),
        registry,
        bubble_fallback: Arc::new(BubbleFallback::default()),
        failover_limit: Arc::new(|| 3),
    });

    let mut readonly_request = request("auto");
    readonly_request.data.readonly = true;
    let result =
        mode_dispatching_executor(executors.clone())(Cancel::detached(), readonly_request).await;
    assert_eq!(result.output, "external reader", "a readonly worker fits");

    let result = mode_dispatching_executor(executors)(Cancel::detached(), request("auto")).await;
    assert_eq!(
        result.output, "local",
        "a writing worker does not fit and falls back"
    );
}
