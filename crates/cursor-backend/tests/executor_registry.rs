//! The executor registry and the failover chain, against the Go behavior
//! in `executor_registry.go` and `executor_failover.go`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::delegation_scheduler::{Cancel, Request, TaskResult};
use cursor_backend::executor_failover::{FailoverConfig, failover_executor};
use cursor_backend::executor_registry::{
    METADATA_ID_KEY, METADATA_PREVIOUS_OUTPUT_KEY, ProbeResult, Registration, Registry,
    attempt_status, capability, failure_class, probe_state,
};
use cursor_backend::supervisor_aggregate::WorkerRequest;
use cursor_backend::supervisor_coordinator::BoxFuture;

fn registration(id: &str, priority: i64, capabilities: &[&str]) -> Registration {
    registration_with(
        id,
        priority,
        capabilities,
        probe_result_ready(capabilities),
        None,
    )
}

fn probe_result_ready(capabilities: &[&str]) -> ProbeResult {
    ProbeResult {
        state: probe_state::READY.into(),
        capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        ..Default::default()
    }
}

fn registration_with(
    id: &str,
    priority: i64,
    capabilities: &[&str],
    probe_result: ProbeResult,
    execute_error: Option<&str>,
) -> Registration {
    registration_scripted(
        id,
        priority,
        capabilities,
        probe_result,
        execute_error,
        None,
    )
}

fn registration_scripted(
    id: &str,
    priority: i64,
    capabilities: &[&str],
    probe_result: ProbeResult,
    execute_error: Option<&str>,
    class: Option<(&str, bool)>,
) -> Registration {
    let execute_error = execute_error.map(str::to_owned);
    let class = class.map(|(name, retry_safe)| (name.to_owned(), retry_safe));
    Registration {
        id: id.into(),
        display_name: String::new(),
        install_url: String::new(),
        enabled: true,
        priority,
        capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        probe: Arc::new(move || {
            let result = probe_result.clone();
            Box::pin(async move { (result, None) })
                as BoxFuture<'static, (ProbeResult, Option<String>)>
        }),
        execute: Arc::new(move |_cancel: Cancel, _request: Request<WorkerRequest>| {
            let error = execute_error.clone();
            let class = class.clone();
            Box::pin(async move {
                let mut result = TaskResult {
                    output: "did it".into(),
                    error,
                    ..Default::default()
                };
                if result.error.is_some() {
                    result.output = String::new();
                    if let Some((class, retry_safe)) = &class {
                        result.failure_class = class.clone();
                        result.retry_safe = *retry_safe;
                    }
                }
                result
            }) as BoxFuture<'static, TaskResult>
        }),
    }
}

fn request() -> Request<WorkerRequest> {
    Request {
        id: "t1".into(),
        ..Default::default()
    }
}

fn cancel() -> Cancel {
    Cancel::detached()
}

#[test]
fn registration_validation_matches_go() {
    let registry = Registry::default();
    for bad in ["", "-x", "_x", ".x", "X1", "has space"] {
        let mut reg = registration("ok-1", 0, &[]);
        reg.id = bad.into();
        assert!(registry.register(reg).is_err(), "{bad:?} is invalid");
    }
    registry.register(registration("first", 0, &[])).unwrap();
    assert!(
        registry.register(registration("first", 0, &[])).is_err(),
        "a duplicate id is an error"
    );
    assert!(registry.unregister("first"));
    assert!(!registry.unregister("first"), "a missing id answers false");
}

#[tokio::test(start_paused = true)]
async fn probes_are_cached_within_the_ttl_and_forced_past_it() {
    let calls = Arc::new(Mutex::new(0usize));
    let probe_calls = calls.clone();
    let mut reg = registration("probe-me", 0, &[capability::READ_WORKSPACE]);
    reg.probe = Arc::new(move || {
        *probe_calls.lock().unwrap() += 1;
        Box::pin(async move { (probe_result_ready(&[capability::READ_WORKSPACE]), None) })
            as BoxFuture<'static, (ProbeResult, Option<String>)>
    });
    let registry = Registry::default();
    registry.register(reg).unwrap();

    let (first, _) = registry.probe("probe-me", false).await;
    assert_eq!(first.state, probe_state::READY);
    assert!(first.installed, "a ready probe is normalized to installed");
    assert_eq!(first.auth_state, "ready");
    registry.probe("probe-me", false).await;
    registry.probe("probe-me", false).await;
    assert_eq!(
        *calls.lock().unwrap(),
        1,
        "the cache answers inside the TTL"
    );

    registry.probe("probe-me", true).await;
    assert_eq!(
        *calls.lock().unwrap(),
        2,
        "a forced probe bypasses the cache"
    );
}

#[tokio::test(start_paused = true)]
async fn concurrent_probes_run_once() {
    let calls = Arc::new(Mutex::new(0usize));
    let probe_calls = calls.clone();
    let mut reg = registration("slow-probe", 0, &[]);
    reg.probe = Arc::new(move || {
        *probe_calls.lock().unwrap() += 1;
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            (probe_result_ready(&[]), None)
        }) as BoxFuture<'static, (ProbeResult, Option<String>)>
    });
    let registry = Registry::default();
    registry.register(reg).unwrap();

    let first = {
        let registry = registry.clone();
        tokio::spawn(async move { registry.probe("slow-probe", false).await })
    };
    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = registry.probe("slow-probe", false).await;
    let (first_result, _) = first.await.unwrap();
    assert_eq!(first_result.state, probe_state::READY);
    assert_eq!(second.0.state, probe_state::READY);
    assert_eq!(
        *calls.lock().unwrap(),
        1,
        "the concurrent probe found the in-flight answer, not a second run"
    );
}

#[tokio::test(start_paused = true)]
async fn a_switchable_failure_cools_down_and_success_clears_it() {
    let registry = Registry::default();
    registry
        .register(registration("flaky", 0, &[capability::READ_WORKSPACE]))
        .unwrap();
    registry.probe("flaky", false).await;

    registry.record_failure("flaky", failure_class::SWITCHABLE, true, "boom");
    assert!(
        registry
            .candidates(&[capability::READ_WORKSPACE.into()])
            .is_empty(),
        "a cooling executor is not a candidate"
    );

    registry.record_success("flaky");
    assert_eq!(
        registry
            .candidates(&[capability::READ_WORKSPACE.into()])
            .len(),
        1,
        "a success clears the cooldown"
    );

    // A terminal failure does not cool down: it would fail every worker the
    // same way rather than flap.
    registry.record_failure("flaky", failure_class::TERMINAL, false, "dead");
    assert_eq!(
        registry
            .candidates(&[capability::READ_WORKSPACE.into()])
            .len(),
        1,
        "a terminal failure does not cool down"
    );
}

#[tokio::test(start_paused = true)]
async fn candidates_include_unprobed_capable_but_eligible_does_not() {
    let registry = Registry::default();
    registry
        .register(registration("fresh", 0, &[capability::READ_WORKSPACE]))
        .unwrap();
    registry
        .register(registration("probed", 1, &[capability::READ_WORKSPACE]))
        .unwrap();
    registry.probe("probed", false).await;

    let required = vec![capability::READ_WORKSPACE.to_owned()];
    let candidates = registry.candidates(&required);
    assert_eq!(candidates.len(), 2, "the unprobed-but-capable takes part");
    assert_eq!(candidates[0].id, "fresh", "priority orders before id");
    assert_eq!(candidates[0].probe.state, probe_state::UNKNOWN);

    let eligible = registry.eligible(&required);
    assert_eq!(eligible.len(), 1, "only the probed-ready is eligible");
    assert_eq!(eligible[0].id, "probed");

    // An executor without the capability is neither.
    let writing = vec![
        capability::READ_WORKSPACE.to_owned(),
        capability::WRITE_WORKSPACE.to_owned(),
    ];
    assert!(registry.candidates(&writing).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_executor_wrapper_stamps_attempts_metadata_and_records_failures() {
    let registry = Registry::default();
    registry
        .register(registration_scripted(
            "worker-exec",
            0,
            &[],
            probe_result_ready(&[]),
            Some("it broke"),
            Some((failure_class::SWITCHABLE, true)),
        ))
        .unwrap();
    let executor = registry.executor("worker-exec").unwrap();
    let result = executor(cancel(), request()).await;

    assert_eq!(result.executor_id, "worker-exec");
    assert_eq!(result.metadata.get(METADATA_ID_KEY).unwrap(), "worker-exec");
    assert_eq!(result.attempts.len(), 1);
    assert_eq!(result.attempts[0].status, attempt_status::FAILED);
    assert_eq!(result.attempts[0].failure_class, failure_class::SWITCHABLE);
    assert!(result.attempts[0].retry_safe);
    assert_eq!(result.attempts[0].error, "it broke");
    // And the failure cooled the executor down.
    assert!(registry.candidates(&[]).is_empty());

    // A success has a completed attempt and clears state.
    registry.record_success("worker-exec");
    let registry2 = Registry::default();
    registry2.register(registration("good", 0, &[])).unwrap();
    let executor = registry2.executor("good").unwrap();
    let result = executor(cancel(), request()).await;
    assert_eq!(result.attempts[0].status, attempt_status::COMPLETED);
    assert!(result.error.is_none());
}

fn failover_registration(id: &str, priority: i64, outcome: &str) -> Registration {
    let outcome = outcome.to_owned();
    let id = id.to_owned();
    let execute_id = id.clone();
    Registration {
        id: id.clone(),
        display_name: String::new(),
        install_url: String::new(),
        enabled: true,
        priority,
        capabilities: vec![capability::READ_WORKSPACE.into()],
        probe: Arc::new(move || {
            Box::pin(async move { (probe_result_ready(&[capability::READ_WORKSPACE]), None) })
                as BoxFuture<'static, (ProbeResult, Option<String>)>
        }),
        execute: Arc::new(move |_cancel: Cancel, _request: Request<WorkerRequest>| {
            let outcome = outcome.clone();
            let id = execute_id.clone();
            Box::pin(async move {
                match outcome.as_str() {
                    "success" => TaskResult {
                        output: format!("output of {id}"),
                        ..Default::default()
                    },
                    "switchable" => TaskResult {
                        output: format!("partial of {id}"),
                        error: Some("flaky failure".into()),
                        failure_class: failure_class::SWITCHABLE.into(),
                        retry_safe: true,
                        ..Default::default()
                    },
                    _ => TaskResult {
                        error: Some("terminal failure".into()),
                        failure_class: failure_class::TERMINAL.into(),
                        retry_safe: false,
                        ..Default::default()
                    },
                }
            }) as BoxFuture<'static, TaskResult>
        }),
    }
}

fn fallback() -> cursor_backend::executor_registry::Execute {
    Arc::new(|_cancel: Cancel, _request: Request<WorkerRequest>| {
        Box::pin(async move {
            TaskResult {
                output: "fallback output".into(),
                ..Default::default()
            }
        }) as BoxFuture<'static, TaskResult>
    })
}

#[tokio::test(start_paused = true)]
async fn failover_stops_at_the_first_success() {
    let registry = Registry::default();
    registry
        .register(failover_registration("a-first", 0, "switchable"))
        .unwrap();
    registry
        .register(failover_registration("b-second", 1, "success"))
        .unwrap();
    registry
        .register(failover_registration("c-third", 2, "terminal"))
        .unwrap();

    let executor = failover_executor(FailoverConfig {
        registry,
        max_attempts: 5,
        required_capabilities: vec![capability::READ_WORKSPACE.into()],
        fallback_id: "local-byok".into(),
        fallback: fallback(),
    });
    let result = executor(cancel(), request()).await;
    assert!(
        result.error.is_none(),
        "the second executor's success stands: {:?}",
        result.error
    );
    assert_eq!(result.output, "output of b-second");
    // Two attempts: the switchable failure and the success; c never ran.
    assert_eq!(result.attempts.len(), 2);
    assert_eq!(result.attempts[0].executor_id, "a-first");
    assert_eq!(result.attempts[1].executor_id, "b-second");
    assert_eq!(result.attempts[0].attempt, 1);
    assert_eq!(result.attempts[1].attempt, 2);
    // The partial output of the failed attempt rides along.
    assert_eq!(
        result.metadata.get(METADATA_PREVIOUS_OUTPUT_KEY).unwrap(),
        "partial of a-first"
    );
}

#[tokio::test(start_paused = true)]
async fn a_terminal_failure_ends_the_chain_without_fallback() {
    let registry = Registry::default();
    registry
        .register(failover_registration("a-first", 0, "terminal"))
        .unwrap();
    registry
        .register(failover_registration("b-second", 1, "success"))
        .unwrap();

    let executor = failover_executor(FailoverConfig {
        registry,
        max_attempts: 5,
        required_capabilities: vec![capability::READ_WORKSPACE.into()],
        fallback_id: "local-byok".into(),
        fallback: fallback(),
    });
    let result = executor(cancel(), request()).await;
    assert_eq!(result.error.as_deref(), Some("terminal failure"));
    assert_eq!(
        result.attempts.len(),
        1,
        "nothing runs after a terminal failure"
    );
}

#[tokio::test(start_paused = true)]
async fn a_switchable_chain_ends_at_the_fallback() {
    let registry = Registry::default();
    registry
        .register(failover_registration("a-first", 0, "switchable"))
        .unwrap();
    registry
        .register(failover_registration("b-second", 1, "switchable"))
        .unwrap();

    let executor = failover_executor(FailoverConfig {
        registry,
        max_attempts: 5,
        required_capabilities: vec![capability::READ_WORKSPACE.into()],
        fallback_id: "local-byok".into(),
        fallback: fallback(),
    });
    let result = executor(cancel(), request()).await;
    assert!(result.error.is_none());
    assert_eq!(result.output, "fallback output");
    assert_eq!(result.executor_id, "local-byok");
    assert_eq!(result.attempts.len(), 3, "two candidates then the fallback");
    assert_eq!(result.attempts[2].executor_id, "local-byok");
    assert_eq!(result.attempts[2].attempt, 3);
    // Both partial outputs are carried, in order.
    assert_eq!(
        result.metadata.get(METADATA_PREVIOUS_OUTPUT_KEY).unwrap(),
        "partial of a-first\n\npartial of b-second"
    );
}

#[tokio::test(start_paused = true)]
async fn the_attempt_limit_caps_the_chain() {
    let registry = Registry::default();
    registry
        .register(failover_registration("a-first", 0, "switchable"))
        .unwrap();
    registry
        .register(failover_registration("b-second", 1, "switchable"))
        .unwrap();
    registry
        .register(failover_registration("c-third", 2, "switchable"))
        .unwrap();

    let executor = failover_executor(FailoverConfig {
        registry,
        max_attempts: 1,
        required_capabilities: vec![capability::READ_WORKSPACE.into()],
        fallback_id: "local-byok".into(),
        fallback: fallback(),
    });
    let result = executor(cancel(), request()).await;
    // One attempt is the budget; the fallback never fits.
    assert_eq!(result.attempts.len(), 1);
    assert_eq!(result.error.as_deref(), Some("flaky failure"));
}
