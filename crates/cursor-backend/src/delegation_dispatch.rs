//! The stream side of starting a delegated Task (the slice of Go's
//! `tryStartDelegatedTask` and `buildDelegatedCursorTaskRequest` in
//! `delegation_cursor.go`/`delegation_multitask.go` that the actor can own).
//!
//! Go reads and writes the mutexed `ActiveStream` from whatever task the
//! delegation spawns. In Rust the actor owns the stream, so this module is
//! the seam: a [`DelegationMirror`] the actor keeps current as execs open
//! and complete, and a [`HandlerSink`] that answers the coordinator's
//! `StreamSink` queries from it and delivers terminal payloads back into
//! the actor's mailbox.
//!
//! Deliberate gaps, each with its owning unit:
//! - the runtimecore subagent profile registry (`ApplySubagentPromptFragment`,
//!   `LookupSubagentProfile`) is not ported, so no prompt fragment is
//!   injected and no tool whitelist/max-steps apply yet
//! - the initial checkpoint publish, the keepalive progress loop, the exec
//!   watchdog registration and the `subagent_runs` terminal registry are
//!   service-layer wiring
//! - the backgrounded-aggregate absorption of a failed delivery belongs to
//!   the follow-up-cancel unit

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use crate::actor::Actor;
use crate::delegation_multitask::StreamSink;
use crate::stream_handler::{DelegationResult, StreamCommand};
use crate::supervisor_aggregate::WorkerRequest;
use crate::supervisor_coordinator::ExecRef;

/// What the actor shares with the tasks a delegation spawns. The actor
/// maintains it at the points where the answer changes: a delegated exec is
/// registered when the aggregate starts, dropped when its result is consumed
/// or the turn is rebuilt, and the startup-cancel latch is set when a cancel
/// lands on the pass the startup belongs to.
#[derive(Clone, Default)]
pub struct DelegationMirror {
    state: Arc<Mutex<MirrorState>>,
    actor: Arc<OnceLock<Actor<StreamCommand, String>>>,
}

#[derive(Default)]
struct MirrorState {
    aggregate_execs: HashSet<String>,
    startup_canceled_pass: Option<i64>,
}

impl DelegationMirror {
    /// The actor posts its own handle once spawned; deliveries before that
    /// simply fail, which the coordinator treats as a dead stream.
    pub fn attach(&self, actor: Actor<StreamCommand, String>) {
        let _ = self.actor.set(actor);
    }

    pub fn register(&self, exec_id: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aggregate_execs
            .insert(exec_id.to_owned());
    }

    pub fn complete(&self, exec_id: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aggregate_execs
            .remove(exec_id);
    }

    /// A new turn drops every pending exec; the aggregates behind them are
    /// no longer current and wind down at their next decision point.
    pub fn clear(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aggregate_execs
            .clear();
    }

    /// Go's cancel latch, provider-pass aware: a cancel of the pass the
    /// startup belongs to aborts it, a cancel an older pass suffered does
    /// not cancel a startup of the pass that replaced it.
    pub fn latch_startup_cancel(&self, provider_pass: i64) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .startup_canceled_pass = Some(provider_pass);
    }
}

/// The coordinator's view of its parent stream, answered from the mirror.
pub struct HandlerSink {
    mirror: DelegationMirror,
}

impl HandlerSink {
    pub fn new(mirror: DelegationMirror) -> Self {
        HandlerSink { mirror }
    }

    fn post(&self, result: DelegationResult) -> Result<(), String> {
        let Some(actor) = self.mirror.actor.get() else {
            return Err("stream actor is not attached".into());
        };
        actor
            .try_post(StreamCommand::DelegationResult(Box::new(result)))
            .map_err(|_| "stream actor is gone".into())
    }
}

impl StreamSink for HandlerSink {
    fn startup_canceled(&self, provider_pass: i64) -> bool {
        if self.mirror.actor.get().is_none_or(|actor| actor.is_done()) {
            return true;
        }
        let state = self.mirror.state.lock().unwrap_or_else(|e| e.into_inner());
        state.startup_canceled_pass == Some(provider_pass)
    }

    fn parent_exec_current(&self, exec_id: &str) -> bool {
        if self.mirror.actor.get().is_none_or(|actor| actor.is_done()) {
            return false;
        }
        self.mirror
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aggregate_execs
            .contains(exec_id)
    }

    fn deliver(
        &self,
        aggregate_id: &str,
        exec_id: &str,
        tool_call_id: &str,
        _provider_pass: i64,
        payload: String,
    ) -> Result<(), String> {
        self.post(DelegationResult {
            exec_id: exec_id.to_owned(),
            aggregate_id: aggregate_id.to_owned(),
            tool_call_id: tool_call_id.to_owned(),
            payload,
        })
    }

    /// Go terminalizes the stream on a failed wait or delivery. The Rust
    /// actor has no stream-failure command yet — that surface is the
    /// service layer's — so the fallback here completes the aggregate's
    /// exec with the failure as its payload: the turn ends with the error
    /// visible rather than hanging on a pending exec until the watchdog.
    fn fail_stream(&self, error: &str) {
        let exec_id = self
            .mirror
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aggregate_execs
            .iter()
            .next()
            .cloned();
        if let Some(exec_id) = exec_id {
            let payload = serde_json::json!({
                "status": "failed",
                "error": error,
            })
            .to_string();
            let _ = self.post(DelegationResult {
                aggregate_id: exec_id.clone(),
                exec_id,
                tool_call_id: String::new(),
                payload,
            });
        }
    }
}

/// Go `buildDelegatedCursorTaskRequest`: the base worker request of a Task
/// invocation. The prompt fragment of the subagent profile registry is a
/// documented gap, so the prompt is the invocation's own.
pub fn build_worker_request(
    args_json: &str,
    parent_request_id: &str,
    exec_id: &str,
    parent_model_id: &str,
    parent_model_name: &str,
) -> Result<WorkerRequest, String> {
    let args: serde_json::Value =
        serde_json::from_str(args_json).map_err(|error| format!("decode task args: {error}"))?;
    let text = |keys: &[&str]| -> String {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(|v| v.as_str()))
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let flag = |keys: &[&str]| -> bool {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(|v| v.as_bool()))
            .unwrap_or(false)
    };
    let subagent_type = text(&["subagent_type", "subagentType"]);
    // Go falls back to the open context's model id — what the stream runs
    // on — and carries the parent's model name separately.
    let mut model_id = text(&["model", "model_id", "modelId"]);
    if model_id.is_empty() {
        model_id = parent_model_id.to_owned();
    }
    let readonly = flag(&["readonly", "readOnly"]);
    let run_in_background = flag(&["run_in_background", "runInBackground"]);
    Ok(WorkerRequest {
        id: exec_id.to_owned(),
        parent_request: parent_request_id.to_owned(),
        parent_exec_id: exec_id.to_owned(),
        args_json: args_json.as_bytes().to_vec(),
        prompt: text(&["prompt"]),
        description: text(&["description"]),
        subagent_type,
        readonly,
        run_in_background,
        model_id,
        model_name: parent_model_name.to_owned(),
        queue_timeout: crate::delegation_workers::WORKER_QUEUE_TIMEOUT,
        timeout: crate::delegation_workers::WORKER_TIMEOUT,
        ..Default::default()
    })
}

/// The exec id a delegation aggregate opens with (Go
/// `fmt.Sprintf("exec-delegation-%d", time.Now().UnixNano())`).
pub fn aggregate_exec_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("exec-delegation-{nanos}")
}

/// The reference the coordinator knows the pending exec by.
pub fn exec_ref(exec_id: &str, tool_call_id: &str, provider_pass: i64) -> ExecRef {
    ExecRef {
        exec_id: exec_id.to_owned(),
        tool_call_id: tool_call_id.to_owned(),
        provider_pass,
    }
}

/// Everything a stream handler needs to delegate Tasks: the shared
/// coordinator, the mirror its deliveries come back through, and the
/// runtime configuration. Go re-reads the configuration per request from
/// the service's provider; here it is constructor-injected with the
/// handler, so a settings change applies to the streams assembled after
/// it — the dynamic re-read is the service layer's to add.
pub struct DelegationHarness {
    pub multitask: crate::delegation_multitask::Multitask,
    pub mirror: DelegationMirror,
    pub config: crate::delegation_runtime::RuntimeConfig,
}

impl DelegationHarness {
    pub fn new(
        multitask: crate::delegation_multitask::Multitask,
        config: crate::delegation_runtime::RuntimeConfig,
    ) -> Self {
        DelegationHarness {
            multitask,
            mirror: DelegationMirror::default(),
            config,
        }
    }

    /// The sink the coordinator is started with: answers from the mirror
    /// this harness shares with the handler.
    pub fn sink(&self) -> Arc<HandlerSink> {
        Arc::new(HandlerSink::new(self.mirror.clone()))
    }
}
