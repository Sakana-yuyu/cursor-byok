//! The worker execution dispatch (Go `executeWorker` in
//! `delegation_multitask.go`): which way a worker runs by its execution
//! mode — through the Cursor client's bubble, locally in this process, or
//! across the failover chain — with the bubble-fallback cooldown shared
//! between every worker of the coordinator.
//!
//! The executors themselves are constructor-injected: what running locally
//! or through the client means is the service assembly's, the dispatch
//! order and the cooldown are what is ported here.

use std::sync::Arc;
use std::time::Instant;

use crate::delegation_batch::{BubbleFallback, is_bubble_creation_timeout};
use crate::delegation_runtime::normalize_execution_mode;
use crate::delegation_scheduler::{Cancel, Request, TaskResult};
use crate::executor_failover::{FailoverConfig, failover_executor};
use crate::executor_registry::{Execute, Registry, capability};
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::BoxFuture;

/// What the dispatch needs (Go the coordinator's service references and
/// the runtime configuration it re-reads per worker).
pub struct ModeExecutors {
    pub cursor: Execute,
    pub local: Execute,
    pub registry: Registry,
    /// Shared with the coordinator so one bubble failure cools every
    /// cursor-mode worker down (Go `cursorBubbleUnavailableUntil`).
    pub bubble_fallback: Arc<BubbleFallback>,
    /// Go re-reads `runtimeConfig().ExecutorFailoverLimit` per dispatch;
    /// the closure keeps that honest for a configuration that can change.
    pub failover_limit: Arc<dyn Fn() -> usize + Send + Sync>,
}

/// Go `delegationExecutorCapabilities`: read-only workers ask less.
fn required_capabilities(request: &Request<WorkerRequest>) -> Vec<String> {
    let mut capabilities = vec![capability::READ_WORKSPACE.to_owned()];
    if !request.data.readonly {
        capabilities.push(capability::WRITE_WORKSPACE.to_owned());
    }
    capabilities
}

/// Go `executeWorker`: the scheduler-facing executor. The visible-progress
/// publisher of the Go original is the service-layer wiring's; the workers
/// report through their sinks either way.
pub fn mode_dispatching_executor(executors: Arc<ModeExecutors>) -> Execute {
    Arc::new(move |cancel: Cancel, request: Request<WorkerRequest>| {
        let executors = executors.clone();
        Box::pin(async move {
            let mode = normalize_execution_mode(&request.data.execution_mode);
            match mode {
                "cursor" => {
                    if executors.bubble_fallback.active(Instant::now()) {
                        return (executors.local)(cancel, request).await;
                    }
                    let result = (executors.cursor)(cancel.clone(), request.clone()).await;
                    if is_bubble_creation_timeout(result.error.as_deref()) {
                        executors.bubble_fallback.mark(Instant::now());
                        return (executors.local)(cancel, request).await;
                    }
                    result
                }
                "local" => (executors.local)(cancel, request).await,
                _ => {
                    let limit = (executors.failover_limit)().max(1);
                    let chain = failover_executor(FailoverConfig {
                        registry: executors.registry.clone(),
                        max_attempts: limit,
                        required_capabilities: required_capabilities(&request),
                        fallback_id: "local-byok".into(),
                        fallback: executors.local.clone(),
                    });
                    chain(cancel, request).await
                }
            }
        }) as BoxFuture<'static, TaskResult>
    })
}
