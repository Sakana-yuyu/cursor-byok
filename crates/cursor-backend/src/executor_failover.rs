//! The failover executor (Go `NewFailoverExecutor` in
//! `executor_failover.go`): auto mode's chain across the registered
//! executors — try the candidates in order while the failure is one a
//! switch would not repeat, carry the partial output forward, and end at
//! the local fallback when the chain runs out.

use std::sync::Arc;

use crate::delegation_scheduler::{Cancel, Request, TaskResult};
use crate::executor_registry::{
    Execute, METADATA_PREVIOUS_OUTPUT_KEY, Registry, attempt_status, failure_class,
};
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::BoxFuture;

/// What builds a failover chain (Go `FailoverExecutorConfig`, with the
/// attempt count and the capabilities as plain values rather than the
/// closures Go re-reads — the caller resolves them when it builds the
/// chain, which is every dispatch in both worlds).
pub struct FailoverConfig {
    pub registry: Registry,
    pub max_attempts: usize,
    pub required_capabilities: Vec<String>,
    pub fallback_id: String,
    pub fallback: Execute,
}

/// Go `NewFailoverExecutor`: the scheduler-facing executor.
pub fn failover_executor(config: FailoverConfig) -> Execute {
    let max_attempts = config.max_attempts.max(1);
    Arc::new(move |cancel: Cancel, request: Request<WorkerRequest>| {
        let registry = config.registry.clone();
        let required = config.required_capabilities.clone();
        let fallback_id = config.fallback_id.clone();
        let fallback = config.fallback.clone();
        Box::pin(async move {
            let candidates = registry.candidates(&required);
            let mut attempts = Vec::new();
            let mut previous_output = String::new();
            let mut last = TaskResult::default();
            let mut ran = false;

            for (index, candidate) in candidates.iter().enumerate() {
                if attempts.len() >= max_attempts {
                    break;
                }
                if cancel.is_cancelled() {
                    return failover_result(last, attempts, previous_output, canceled_error());
                }
                // An unprobed candidate is probed before it runs; what does
                // not probe ready or lacks the capabilities is skipped (Go's
                // contract on Candidates).
                if candidate.probe.state == crate::executor_registry::probe_state::UNKNOWN {
                    let (probe, probe_error) = registry.probe(&candidate.id, false).await;
                    if cancel.is_cancelled() {
                        return failover_result(last, attempts, previous_output, canceled_error());
                    }
                    if probe_error.is_some()
                        || probe.state != crate::executor_registry::probe_state::READY
                        || !crate::executor_registry::capabilities_contain(
                            &probe.capabilities,
                            &required,
                        )
                    {
                        continue;
                    }
                }
                let executor = match registry.executor(&candidate.id) {
                    Ok(executor) => executor,
                    Err(error) => {
                        let failure = Some(error);
                        let result = TaskResult {
                            error: failure.clone(),
                            ..Default::default()
                        };
                        return failover_result(result, attempts, previous_output, failure);
                    }
                };
                let result = executor(cancel.clone(), request.clone()).await;
                attempts = append_renumbered(attempts, &result.attempts);
                if !result.output.trim().is_empty() && result.error.is_some() {
                    previous_output = append_previous_output(&previous_output, &result.output);
                }
                if result.error.is_none() {
                    return failover_result(result, attempts, previous_output, None);
                }
                if cancel.is_cancelled() {
                    let error = result.error.clone();
                    return failover_result(result, attempts, previous_output, error);
                }
                let switchable =
                    result.failure_class == failure_class::SWITCHABLE && result.retry_safe;
                let is_last_candidate = index == candidates.len() - 1;
                last = result;
                ran = true;
                if !switchable {
                    let error = last.error.clone();
                    return failover_result(last, attempts, previous_output, error);
                }
                if is_last_candidate && attempts.len() < max_attempts {
                    return run_fallback(
                        &cancel,
                        &request,
                        &fallback_id,
                        &fallback,
                        attempts,
                        previous_output,
                    )
                    .await;
                }
            }

            if attempts.len() < max_attempts {
                return run_fallback(
                    &cancel,
                    &request,
                    &fallback_id,
                    &fallback,
                    attempts,
                    previous_output,
                )
                .await;
            }
            if ran && last.error.is_some() {
                let error = last.error.clone();
                return failover_result(last, attempts, previous_output, error);
            }
            failover_result(
                last,
                attempts,
                previous_output,
                Some("no eligible delegation executor".into()),
            )
        }) as BoxFuture<'static, TaskResult>
    })
}

/// Go `executeFallback`: the local adapter ends the chain, its attempt
/// numbered after everything before it.
async fn run_fallback(
    cancel: &Cancel,
    request: &Request<WorkerRequest>,
    fallback_id: &str,
    fallback: &Execute,
    attempts: Vec<crate::executor_registry::AttemptSnapshot>,
    previous_output: String,
) -> TaskResult {
    let id = if fallback_id.trim().is_empty() {
        "fallback".to_owned()
    } else {
        fallback_id.to_owned()
    };
    let started_at = std::time::SystemTime::now();
    let result = fallback(cancel.clone(), request.clone()).await;
    let finished_at = std::time::SystemTime::now();
    let mut result = result;
    let mut attempt = crate::executor_registry::AttemptSnapshot {
        executor_id: id.clone(),
        attempt: attempts.len() + 1,
        status: attempt_status::COMPLETED.into(),
        started_at: Some(started_at),
        finished_at: Some(finished_at),
        ..Default::default()
    };
    if let Some(error) = result.error.clone() {
        attempt.status = if cancel.is_cancelled() {
            attempt_status::CANCELED.into()
        } else {
            attempt_status::FAILED.into()
        };
        attempt.failure_class = result.failure_class.clone();
        attempt.retry_safe = result.retry_safe;
        attempt.diagnostic_code = result.error_code.clone();
        attempt.error = error;
    }
    result.executor_id = id;
    result.attempts = attempts;
    result.attempts.push(attempt);
    let error = result.error.clone();
    let trail = result.attempts.clone();
    failover_result(result, trail, previous_output, error)
}

/// Go `appendRenumberedAttempts`: each incoming attempt is numbered after
/// what the chain already went through.
fn append_renumbered(
    mut target: Vec<crate::executor_registry::AttemptSnapshot>,
    source: &[crate::executor_registry::AttemptSnapshot],
) -> Vec<crate::executor_registry::AttemptSnapshot> {
    for attempt in source {
        let mut attempt = attempt.clone();
        attempt.attempt = target.len() + 1;
        target.push(attempt);
    }
    target
}

/// Go `appendPreviousOutput`.
fn append_previous_output(current: &str, output: &str) -> String {
    let output = output.trim();
    if output.is_empty() {
        return current.to_owned();
    }
    if current.trim().is_empty() {
        return output.to_owned();
    }
    format!("{current}\n\n{output}")
}

/// Go `failoverResult`: the attempts and the carried partial output are
/// part of the answer whichever way it went.
fn failover_result(
    mut result: TaskResult,
    attempts: Vec<crate::executor_registry::AttemptSnapshot>,
    previous_output: String,
    error: Option<String>,
) -> TaskResult {
    result.attempts = attempts;
    result.error = error;
    if !previous_output.trim().is_empty() {
        result
            .metadata
            .insert(METADATA_PREVIOUS_OUTPUT_KEY.to_owned(), previous_output);
    }
    result
}

fn canceled_error() -> Option<String> {
    Some("context canceled".into())
}
