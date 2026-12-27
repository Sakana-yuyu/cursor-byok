//! The assembly of the whole delegation harness (Go the service's wiring
//! of `localDelegation`, `cursorDelegation`, the executor registry and the
//! multitask coordinator): the scheduler, the mode-dispatching executor
//! over the local adapter, and the supervisor coordinator, as one piece.
//!
//! The service layer's hooks — what a model channel is, where the parent
//! conversations live, what summarizes, the MCP runtime — arrive injected;
//! what is here is the order they become a harness in.
//!
//! The construction is circular by nature: the scheduler runs the
//! executor, the executor's local adapter publishes checkpoints into the
//! scheduler. Go hides it in the context-carried publisher; here the
//! scheduler starts with a forwarding executor whose target is set once
//! the adapter exists.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::delegated_compaction::SummaryProvider;
use crate::delegated_exec::{CursorBridge, McpRuntime};
use crate::delegated_prepare::Compiler;
use crate::delegated_runner::UsageRecord;
use crate::delegation_batch::BubbleFallback;
use crate::delegation_dispatch::DelegationHarness;
use crate::delegation_execute::{ModeExecutors, mode_dispatching_executor};
use crate::delegation_local::{
    ChannelResolver, LearnContextWindow, LocalAdapter, ParentConversation, VisibleHook,
};
use crate::delegation_multitask::Multitask;
use crate::delegation_runtime::RuntimeConfig;
use crate::delegation_scheduler::{
    Cancel, Config as SchedulerConfig, Executor, Request, Scheduler, TaskResult,
};
use crate::executor_registry::{Execute, Registry};
use crate::model::send::Timeouts;
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::{BoxFuture, Coordinator as Supervisor, Reviewer};

/// What the local workers are assembled from (the service layer's half).
pub struct LocalHooks {
    pub compiler: Arc<dyn Compiler + Send + Sync>,
    pub channel_for: ChannelResolver,
    pub parent_conversation: ParentConversation,
    pub summaries: Arc<dyn Fn() -> Box<dyn SummaryProvider> + Send + Sync>,
    pub mcp: Option<Arc<dyn Fn() -> Box<dyn McpRuntime> + Send + Sync>>,
    pub bridge: Option<Arc<dyn Fn() -> Box<dyn CursorBridge> + Send + Sync>>,
    pub learn_context_window: LearnContextWindow,
    pub visible: VisibleHook,
    pub usage: Arc<dyn Fn(UsageRecord) + Send + Sync>,
    pub timeouts: Timeouts,
    pub first_event_timeout: Duration,
    /// 0 takes the loop's default.
    pub max_passes: usize,
}

/// What a harness is assembled from.
pub struct HarnessHooks {
    pub local: LocalHooks,
    /// The cursor-mode executor: workers the client runs in its bubbles.
    pub cursor: Execute,
    /// The external executors the auto mode chains over.
    pub registry: Registry,
    /// Reviews the supervised workers.
    pub reviewer: Arc<dyn Reviewer>,
    /// Go re-reads the failover limit from the runtime configuration per
    /// dispatch; the closure keeps that honest.
    pub failover_limit: Arc<dyn Fn() -> usize + Send + Sync>,
    pub scheduler_config: SchedulerConfig,
    pub runtime_config: RuntimeConfig,
}

/// An executor whose target is set after construction: the scheduler is
/// built with it, the real executor arrives once the local adapter exists.
#[derive(Default, Clone)]
struct Forwarded {
    target: Arc<Mutex<Option<Execute>>>,
}

impl Forwarded {
    fn executor(&self) -> Executor<WorkerRequest> {
        let forwarded = self.clone();
        Arc::new(move |cancel: Cancel, request: Request<WorkerRequest>| {
            let forwarded = forwarded.clone();
            Box::pin(async move {
                let target = forwarded.target.lock().unwrap().clone();
                match target {
                    Some(target) => target(cancel, request).await,
                    None => TaskResult {
                        error: Some("delegation executor is not assembled yet".into()),
                        ..Default::default()
                    },
                }
            }) as BoxFuture<'static, TaskResult>
        })
    }
}

/// The whole harness, wired the way Go's service wires it (Go
/// `newMultitaskDelegationCoordinator` over the service's adapters).
pub fn build_harness(hooks: HarnessHooks) -> DelegationHarness {
    let forwarded = Forwarded::default();
    let scheduler = Scheduler::new(hooks.scheduler_config, forwarded.executor());
    let adapter = Arc::new(LocalAdapter {
        compiler: hooks.local.compiler,
        channel_for: hooks.local.channel_for,
        parent_conversation: hooks.local.parent_conversation,
        summaries: hooks.local.summaries,
        mcp: hooks.local.mcp,
        bridge: hooks.local.bridge,
        learn_context_window: hooks.local.learn_context_window,
        visible: hooks.local.visible,
        usage: hooks.local.usage,
        scheduler: scheduler.clone(),
        timeouts: hooks.local.timeouts,
        first_event_timeout: hooks.local.first_event_timeout,
        max_passes: hooks.local.max_passes,
        sequence: Default::default(),
    });
    let executors = Arc::new(ModeExecutors {
        cursor: hooks.cursor,
        local: adapter.executor(),
        registry: hooks.registry,
        bubble_fallback: Arc::new(BubbleFallback::default()),
        failover_limit: hooks.failover_limit,
    });
    *forwarded.target.lock().unwrap() = Some(mode_dispatching_executor(executors));
    let supervisor = Supervisor::new(scheduler.clone(), hooks.reviewer);
    let multitask = Multitask::new(scheduler, supervisor);
    DelegationHarness::new(multitask, hooks.runtime_config)
}
