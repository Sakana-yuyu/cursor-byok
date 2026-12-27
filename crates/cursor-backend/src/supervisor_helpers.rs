//! Small pure helpers of the Go supervisor coordinator
//! (`supervisor_coordinator.go`) that need no aggregate state.

use std::collections::BTreeMap;

use crate::loop_detector::Checkpoint;

/// Go `supervisionCheckpointReadyForReview`.
pub fn checkpoint_ready_for_review(checkpoint: &Checkpoint) -> bool {
    if !checkpoint.recent_tool_names.is_empty() || !checkpoint.changed_file_summaries.is_empty() {
        return true;
    }
    if !checkpoint.blocker.trim().is_empty() {
        return true;
    }
    matches!(
        checkpoint.phase.as_str(),
        "completed" | "failed" | "canceled"
    )
}

/// Go `supervisorDecisionGuidance`: the summary, else the reason, trimmed.
pub fn decision_guidance(summary: &str, reason: &str) -> String {
    let summary = summary.trim();
    if summary.is_empty() {
        reason.trim().to_string()
    } else {
        summary.to_string()
    }
}

/// Go `allowedToolNames`: enabled names, trimmed, sorted; `None` when empty.
pub fn allowed_tool_names(permissions: &BTreeMap<String, bool>) -> Option<Vec<String>> {
    if permissions.is_empty() {
        return None;
    }
    let mut allowed: Vec<String> = permissions
        .iter()
        .filter(|(_, enabled)| **enabled)
        .map(|(name, _)| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    allowed.sort();
    Some(allowed)
}

/// Go `issueCodeOrDefault`.
pub fn issue_code_or_default<'a>(code: Option<&'a str>, fallback: &'a str) -> &'a str {
    match code {
        Some(code) if !code.trim().is_empty() => code,
        _ => fallback,
    }
}

/// Go `issueSummary`.
pub fn issue_summary(summary: Option<&str>) -> String {
    summary.map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Go `staleEventReason`.
pub fn stale_event_reason(prefix: &str, detail: &str) -> String {
    let (prefix, detail) = (prefix.trim(), detail.trim());
    if prefix.is_empty() {
        detail.to_string()
    } else if detail.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}: {detail}")
    }
}

/// Go `resolveSupervisorModelID`.
pub fn resolve_supervisor_model_id(supervisor_model: &str, base_model: &str) -> String {
    let id = supervisor_model.trim();
    if id.is_empty() { base_model.trim() } else { id }.to_string()
}

/// Go `supervisionStatusFromTaskStatus` (unknown statuses count as completed).
pub fn supervision_status_from_task_status(status: &str) -> &'static str {
    match status {
        "failed" | "timed_out" => "failed",
        "canceled" => "canceled",
        "running" => "running",
        _ => "completed",
    }
}

/// What `buildWorkerSupervisionContract` reads of a worker's request.
#[derive(Clone, Debug, Default)]
pub struct Worker {
    pub id: String,
    pub description: String,
    pub prompt: String,
    pub subagent_type: String,
    pub workspace_hint: String,
    pub tool_permission: BTreeMap<String, bool>,
    pub timeout: std::time::Duration,
}

/// What it reads of the runtime configuration.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub max_corrections: i64,
    pub max_retries: i64,
    pub max_rounds: i64,
}

/// A worker's supervision contract (Go `SupervisionTaskContract`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerContract {
    pub aggregate_id: String,
    pub task_id: String,
    pub round: i64,
    pub goal: String,
    pub scope: String,
    pub role: String,
    pub allowed_tools: Vec<String>,
    pub expected_output: String,
    pub done_criteria: Vec<String>,
    pub max_corrections: i64,
    pub max_retries: i64,
    pub max_rounds: i64,
    pub checkpoint_interval: std::time::Duration,
    pub timeout: std::time::Duration,
    pub failure_policy: String,
    pub workspace_hint: String,
}

fn first_non_empty_trimmed(first: &str, second: &str) -> String {
    let first = first.trim();
    if first.is_empty() {
        second.trim().to_string()
    } else {
        first.to_string()
    }
}

/// Go `buildWorkerSupervisionContract`. The allowed tools keep the map's
/// order, which Go leaves unspecified; here it is sorted.
pub fn build_worker_contract(
    aggregate_id: &str,
    worker: &Worker,
    limits: Limits,
) -> WorkerContract {
    use crate::tool_result_replay::truncate_text;
    let allowed_tools = allowed_tool_names(&worker.tool_permission).unwrap_or_default();
    let mut done_criteria = Vec::with_capacity(2);
    let description = worker.description.trim();
    if !description.is_empty() {
        done_criteria.push(description.to_string());
    }
    let prompt = worker.prompt.trim();
    if !prompt.is_empty() {
        done_criteria.push(truncate_text("Supervisor criteria", prompt, 1024));
    }
    let goal = if description.is_empty() {
        truncate_text("Supervisor goal", &worker.prompt, 2048)
    } else {
        description.to_string()
    };
    let role = first_non_empty_trimmed(&worker.subagent_type, "generalPurpose");
    let expected = first_non_empty_trimmed(&worker.description, "Return a concise worker result.");
    WorkerContract {
        aggregate_id: aggregate_id.trim().to_string(),
        task_id: worker.id.trim().to_string(),
        round: 1,
        goal: goal.trim().to_string(),
        scope: worker.workspace_hint.trim().to_string(),
        role,
        allowed_tools,
        expected_output: expected,
        done_criteria,
        max_corrections: limits.max_corrections,
        max_retries: limits.max_retries,
        max_rounds: limits.max_rounds,
        checkpoint_interval: crate::loop_detector::DEFAULT_CHECKPOINT_INTERVAL,
        timeout: worker.timeout,
        failure_policy: "isolate_failure".into(),
        workspace_hint: worker.workspace_hint.trim().to_string(),
    }
}

/// What `resolveReviewCheckpoint` reads of a task snapshot.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub checkpoint: Option<Checkpoint>,
    pub supervision_status: String,
    pub error: String,
    pub progress_summary: String,
    pub finished_at: Option<time::OffsetDateTime>,
}

/// Go `resolveReviewCheckpoint`: the snapshot's own checkpoint (its round
/// defaulting to the contract's), or one made up from how the task ended.
pub fn resolve_review_checkpoint(contract_round: i64, snapshot: &Snapshot) -> Checkpoint {
    // `Checkpoint` does not hold the aggregate and task ids Go sets here.
    if let Some(checkpoint) = &snapshot.checkpoint {
        let mut checkpoint = checkpoint.clone();
        if checkpoint.round <= 0 {
            checkpoint.round = contract_round;
        }
        return checkpoint;
    }
    Checkpoint {
        aggregate_id: String::new(),
        task_id: String::new(),
        round: contract_round,
        phase: snapshot.supervision_status.clone(),
        step: 0,
        recent_tool_names: Vec::new(),
        changed_file_summaries: Vec::new(),
        progress_summary: String::new(),
        blocker: snapshot.error.trim().to_string(),
        effective_progress_at: snapshot.finished_at,
        event_sequence: 0,
    }
}

/// Go `currentProgressSummary`.
pub fn current_progress_summary(snapshot: &Snapshot) -> String {
    let own = snapshot.progress_summary.trim();
    if !own.is_empty() {
        return own.to_string();
    }
    snapshot
        .checkpoint
        .as_ref()
        .map(|c| c.progress_summary.trim().to_string())
        .unwrap_or_default()
}

/// What `allowedActions` reads of a task's progress.
#[derive(Clone, Copy, Debug, Default)]
pub struct TaskProgress {
    pub round: i64,
    pub retries: i64,
    pub corrections: i64,
    pub escalation_used: bool,
    pub max_rounds: i64,
    pub max_retries: i64,
    pub max_corrections: i64,
}

/// What `allowedActions` reads of the configuration and the task's snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActionFacts {
    pub allow_reassign: bool,
    /// A model to reassign to exists (`nextReassignedModelLocked` finds one).
    pub reassign_model_available: bool,
    pub allow_escalate: bool,
    /// The reviewer, supervisor or base model is named.
    pub escalate_model_available: bool,
    pub task_terminal: bool,
    pub task_completed: bool,
}

/// Go `allowedActions` for a task that exists; a missing aggregate or task
/// allows only `["accept", "circuit_open"]`.
pub fn allowed_actions(task: Option<&TaskProgress>, facts: &ActionFacts) -> Vec<&'static str> {
    let mut actions = vec!["accept", "circuit_open"];
    let Some(task) = task else {
        return actions;
    };
    let can_continue = !facts.task_terminal || facts.task_completed;
    let can_spawn_followup = task.round < task.max_rounds;
    let can_retry = can_spawn_followup && task.retries < task.max_retries;
    let can_correct = can_spawn_followup && task.corrections < task.max_corrections;
    if can_continue || can_retry {
        actions.push("continue");
    }
    if can_correct {
        actions.push("correct");
    }
    if can_retry {
        actions.push("retry");
    }
    if facts.allow_reassign && can_spawn_followup && facts.reassign_model_available {
        actions.push("reassign");
    }
    if facts.allow_escalate
        && can_spawn_followup
        && !task.escalation_used
        && facts.escalate_model_available
    {
        actions.push("escalate");
    }
    actions
}

/// Go `delegatedStatusTerminal`.
pub fn delegated_status_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "canceled" | "timed_out")
}

/// Go `checkpointSupersedesPendingReview`: whether a new checkpoint is newer
/// than the one under review, by sequence and by progress time. `previous` is
/// the earlier checkpoint's `(event_sequence, effective_progress_at)`;
/// `checkpoint` the new one's.
pub fn checkpoint_supersedes_pending_review(
    previous: Option<(u64, Option<time::OffsetDateTime>)>,
    checkpoint: (u64, Option<time::OffsetDateTime>),
) -> bool {
    let Some((previous_sequence, previous_progress)) = previous else {
        return true;
    };
    if checkpoint.0 <= previous_sequence {
        return false;
    }
    let Some(progress) = checkpoint.1 else {
        return false;
    };
    previous_progress.is_none_or(|previous| progress > previous)
}

/// Go `workerSnapshotAlreadyHandled`.
pub fn worker_snapshot_already_handled(sequence: u64, last_sequence: u64) -> bool {
    sequence > 0 && sequence <= last_sequence
}

/// The most tool signatures a task remembers.
pub const MAX_RECENT_TOOL_SIGNATURES: usize = 12;

/// Go `recordRecentToolSignatures`: appends the signatures of the
/// checkpoint's recent tool names, keeping the latest twelve.
pub fn record_recent_tool_signatures(recent: &mut Vec<String>, tool_names: &[String]) {
    use crate::tool_signature::{normalize_value, signature};
    let current: Vec<String> = tool_names
        .iter()
        .map(|name| {
            if name.contains('#') {
                normalize_value(name)
            } else {
                signature(name, "")
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if current.is_empty() {
        return;
    }
    recent.extend(current);
    if recent.len() > MAX_RECENT_TOOL_SIGNATURES {
        let drop = recent.len() - MAX_RECENT_TOOL_SIGNATURES;
        recent.drain(..drop);
    }
}
