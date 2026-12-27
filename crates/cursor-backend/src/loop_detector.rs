//! Spotting a worker that is stuck (Go `delegation/loop_detector.go` and
//! the types of `delegation/supervision.go`): the same action again and
//! again, the same failure, no progress, files outside its scope, or a
//! claim of being done with nothing to show.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use time::OffsetDateTime;

use crate::delegation_sanitize::{
    first_path_token, normalize_path, path_tokens, rooted_or_volume_relative, sanitize_text,
};
use crate::skill_store::go_lower;
use crate::tool_signature::normalize_value;

pub const DEFAULT_REPEATED_ACTION_THRESHOLD: usize = 3;
pub const DEFAULT_REPEATED_FAILURE_THRESHOLD: usize = 2;
pub const DEFAULT_CHECKPOINT_INTERVAL: Duration = Duration::from_millis(1500);
const MAX_CHANGED_FILES_PER_ISSUE: usize = 4;
const MAX_SCOPE_DRIFT_FILES: usize = 3;

pub const STATUS_CHECKPOINTING: &str = "checkpointing";
const STATUSES: [&str; 13] = [
    "planned",
    "dispatched",
    "running",
    "checkpointing",
    "reviewing",
    "correcting",
    "retrying",
    "reassigning",
    "escalated",
    "completed",
    "failed",
    "canceled",
    "circuit_open",
];
const ISSUE_CODES: [&str; 11] = [
    "tool_failure",
    "no_progress",
    "repeated_action",
    "scope_drift",
    "missing_evidence",
    "timeout",
    "model_failure",
    "review_failure",
    "correction_limit",
    "retry_limit",
    "round_limit",
];

/// What a supervisor expects of one task.
#[derive(Clone, Debug, Default)]
pub struct Contract {
    pub scope: String,
    pub expected_output: String,
    pub done_criteria: Vec<String>,
    pub checkpoint_interval: Duration,
    pub workspace_hint: String,
}

/// What a worker reports at a checkpoint. A missing time is the zero time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checkpoint {
    pub aggregate_id: String,
    pub task_id: String,
    pub round: i64,
    pub phase: String,
    pub step: i64,
    pub recent_tool_names: Vec<String>,
    pub changed_file_summaries: Vec<String>,
    pub progress_summary: String,
    pub blocker: String,
    pub effective_progress_at: Option<OffsetDateTime>,
    pub event_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub code: String,
    pub summary: String,
    pub tool_signature: String,
    pub changed_files: Vec<String>,
    pub round: i64,
    pub step: i64,
    pub detected_at: OffsetDateTime,
}

#[derive(Clone, Debug)]
pub struct Input {
    pub contract: Option<Contract>,
    pub current: Checkpoint,
    pub previous: Option<Checkpoint>,
    pub tool_signature: String,
    pub recent_tool_signatures: Vec<String>,
    pub changed_files: Vec<String>,
    pub error_text: String,
    pub previous_error_text: String,
    pub output_summary: String,
    pub previous_output_summary: String,
    pub result_metadata: BTreeMap<String, String>,
    pub previous_result_metadata: BTreeMap<String, String>,
    pub claimed_completion: bool,
    pub now: OffsetDateTime,
}

/// The values of `values` trimmed, without the empty ones.
pub fn clone_string_slice(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .collect()
}

pub fn normalize_supervision_status(value: &str) -> String {
    let lowered = go_lower(value.trim());
    STATUSES
        .iter()
        .find(|status| **status == lowered)
        .map(|status| (*status).to_owned())
        .unwrap_or_default()
}

pub fn normalize_issue_code(value: &str) -> String {
    let lowered = go_lower(value.trim());
    ISSUE_CODES
        .iter()
        .find(|code| **code == lowered)
        .map(|code| (*code).to_owned())
        .unwrap_or_default()
}

fn utc(at: Option<OffsetDateTime>) -> Option<OffsetDateTime> {
    at.map(|at| at.to_offset(time::UtcOffset::UTC))
}

pub fn normalize_worker_checkpoint(mut checkpoint: Checkpoint) -> Checkpoint {
    checkpoint.round = checkpoint.round.max(0);
    let phase = normalize_supervision_status(&checkpoint.phase);
    checkpoint.phase = if phase.is_empty() {
        STATUS_CHECKPOINTING.into()
    } else {
        phase
    };
    checkpoint.step = checkpoint.step.max(0);
    checkpoint.recent_tool_names = clone_string_slice(&checkpoint.recent_tool_names);
    checkpoint.changed_file_summaries = clone_string_slice(&checkpoint.changed_file_summaries);
    checkpoint.progress_summary = checkpoint.progress_summary.trim().to_owned();
    checkpoint.blocker = checkpoint.blocker.trim().to_owned();
    checkpoint.effective_progress_at = utc(checkpoint.effective_progress_at);
    checkpoint
}

pub fn normalize_supervised_worker_checkpoint(
    checkpoint: Checkpoint,
    workspace_hint: &str,
) -> Checkpoint {
    let mut checkpoint = normalize_worker_checkpoint(checkpoint);
    checkpoint.changed_file_summaries =
        normalize_changed_file_summaries(&checkpoint.changed_file_summaries, workspace_hint);
    checkpoint.progress_summary = sanitize_text(&checkpoint.progress_summary, workspace_hint);
    checkpoint.blocker = sanitize_text(&checkpoint.blocker, workspace_hint);
    checkpoint
}

fn sanitize_changed_file_summary(summary: &str, workspace_hint: &str) -> String {
    let summary = summary.trim();
    if summary.is_empty() {
        return String::new();
    }
    if rooted_or_volume_relative(summary) {
        return normalize_path(summary, workspace_hint);
    }
    if let Some(found) = first_path_token(summary) {
        return normalize_path(&found, workspace_hint);
    }
    sanitize_text(summary, workspace_hint)
}

pub fn normalize_changed_file_summaries(values: &[String], workspace_hint: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for value in values {
        let candidate = sanitize_changed_file_summary(value, workspace_hint);
        if candidate.is_empty() || !seen.insert(candidate.clone()) {
            continue;
        }
        result.push(candidate);
    }
    result
}

fn sanitize_result_metadata(
    metadata: &BTreeMap<String, String>,
    workspace_hint: &str,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for (key, value) in metadata {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let safe = sanitize_text(value, workspace_hint);
        if !safe.is_empty() {
            result.insert(key.to_owned(), safe);
        }
    }
    result
}

fn error_fingerprint(value: &str, workspace_hint: &str) -> String {
    go_lower(&sanitize_text(value, workspace_hint))
        .trim()
        .to_owned()
}

fn normalize_signatures(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| normalize_value(value))
        .filter(|value| !value.is_empty())
        .collect()
}

fn normalize_input(mut input: Input) -> Input {
    let hint = input
        .contract
        .as_ref()
        .map(|contract| contract.workspace_hint.clone())
        .unwrap_or_default();
    if input.contract.is_some() {
        input.current = normalize_supervised_worker_checkpoint(input.current, &hint);
        input.previous = input
            .previous
            .map(|previous| normalize_supervised_worker_checkpoint(previous, &hint));
    } else {
        input.current = normalize_worker_checkpoint(input.current);
        input.previous = input.previous.map(normalize_worker_checkpoint);
    }
    input.tool_signature = normalize_value(&input.tool_signature);
    input.recent_tool_signatures = normalize_signatures(&input.recent_tool_signatures);
    input.changed_files = normalize_changed_file_summaries(&input.changed_files, &hint);
    input.error_text = error_fingerprint(&input.error_text, &hint);
    let previous_error = if input.previous_error_text.is_empty() {
        input
            .previous
            .as_ref()
            .map(|previous| previous.blocker.clone())
            .unwrap_or_default()
    } else {
        input.previous_error_text.clone()
    };
    input.previous_error_text = error_fingerprint(&previous_error, &hint);
    input.output_summary = sanitize_text(&input.output_summary, &hint);
    input.previous_output_summary = sanitize_text(&input.previous_output_summary, &hint);
    input.result_metadata = sanitize_result_metadata(&input.result_metadata, &hint);
    input.previous_result_metadata =
        sanitize_result_metadata(&input.previous_result_metadata, &hint);
    input.now = input.now.to_offset(time::UtcOffset::UTC);
    input
}

fn trimmed_equal(left: &[String], right: &[String]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.trim() == right.trim())
}

fn current_changed_files(input: &Input) -> Vec<String> {
    if input.changed_files.is_empty() {
        input.current.changed_file_summaries.clone()
    } else {
        input.changed_files.clone()
    }
}

fn current_strategy_signature(input: &Input) -> String {
    let recent = &input.recent_tool_signatures;
    if !input.tool_signature.is_empty() {
        input.tool_signature.clone()
    } else if let Some(last) = recent.last() {
        // With one signature or more, the last (a single one is also last).
        last.clone()
    } else {
        String::new()
    }
}

fn previous_strategy_signature(input: &Input) -> String {
    let recent = &input.recent_tool_signatures;
    if recent.len() >= 2 {
        return recent[recent.len() - 2].clone();
    }
    current_strategy_signature(input)
}

fn output_fingerprint(summary: &str, metadata: &BTreeMap<String, String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !summary.trim().is_empty() {
        parts.push(summary.trim().to_owned());
    }
    for key in ["output", "final_message", "final_output", "result"] {
        if let Some(value) = metadata.get(key)
            && !value.trim().is_empty()
        {
            parts.push(value.trim().to_owned());
        }
    }
    parts.join("\n")
}

fn progress_fingerprint(checkpoint: &Checkpoint) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !checkpoint.progress_summary.trim().is_empty() {
        parts.push(checkpoint.progress_summary.trim());
    }
    if !checkpoint.blocker.trim().is_empty() {
        parts.push(checkpoint.blocker.trim());
    }
    parts.join("\n")
}

fn meaningful_state_advance(input: &Input) -> bool {
    input.previous.as_ref().is_some_and(|previous| {
        progress_fingerprint(&input.current) != progress_fingerprint(previous)
    })
}

fn has_meaningful_progress(input: &Input) -> bool {
    let Some(previous) = &input.previous else {
        return false;
    };
    if !trimmed_equal(
        &current_changed_files(input),
        &previous.changed_file_summaries,
    ) {
        return true;
    }
    if current_strategy_signature(input) != previous_strategy_signature(input) {
        return true;
    }
    if output_fingerprint(&input.output_summary, &input.result_metadata)
        != output_fingerprint(
            &input.previous_output_summary,
            &input.previous_result_metadata,
        )
    {
        return true;
    }
    meaningful_state_advance(input)
}

fn has_recovery_strategy_change(input: &Input) -> bool {
    let Some(previous) = &input.previous else {
        return true;
    };
    if !trimmed_equal(
        &current_changed_files(input),
        &previous.changed_file_summaries,
    ) {
        return true;
    }
    if current_strategy_signature(input) != previous_strategy_signature(input) {
        return true;
    }
    if output_fingerprint(&input.output_summary, &input.result_metadata)
        != output_fingerprint(
            &input.previous_output_summary,
            &input.previous_result_metadata,
        )
    {
        return true;
    }
    meaningful_state_advance(input)
}

/// How many of the latest signatures, counted from the end, equal `current`.
fn trailing_count(recent: &[String], current: &str) -> usize {
    let mut signatures = recent.to_vec();
    if signatures.last().map(String::as_str) != Some(current) {
        signatures.push(current.to_owned());
    }
    signatures
        .iter()
        .rev()
        .take_while(|signature| signature.as_str() == current)
        .count()
}

fn repeated_failure_count(input: &Input) -> usize {
    let current = current_strategy_signature(input);
    if current.is_empty() {
        return 0;
    }
    trailing_count(&input.recent_tool_signatures, &current)
}

fn classify_failure(value: &str) -> &'static str {
    let any = |needles: &[&str]| needles.iter().any(|needle| value.contains(needle));
    if any(&["deadline exceeded", "timed out", "timeout"]) {
        "timeout"
    } else if any(&[
        "provider error",
        "model",
        "rate limit",
        "context length",
        "overloaded",
        "quota",
    ]) {
        "model_failure"
    } else {
        "tool_failure"
    }
}

fn has_output_evidence(input: &Input) -> bool {
    !output_fingerprint(&input.output_summary, &input.result_metadata).is_empty()
}

fn has_done_criteria_evidence(contract: &Contract, input: &Input) -> bool {
    let corpus = go_lower(&format!(
        "{}\n{}",
        input.current.progress_summary, input.output_summary
    ));
    let corpus = corpus.trim();
    if corpus.is_empty() {
        return false;
    }
    for criterion in &contract.done_criteria {
        let criterion = go_lower(criterion.trim());
        if !criterion.is_empty() && corpus.contains(&criterion) {
            return true;
        }
    }
    let expected = go_lower(contract.expected_output.trim());
    !expected.is_empty() && corpus.contains(&expected)
}

fn scope_matchers(scope: &str, workspace_hint: &str) -> Vec<String> {
    let scope = scope.trim();
    if scope.is_empty() {
        return Vec::new();
    }
    if !scope.contains([',', ';', '\r', '\n']) {
        let normalized = normalize_path(scope, workspace_hint);
        if !normalized.is_empty() {
            return vec![normalized];
        }
    }
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for found in path_tokens(scope) {
        let normalized = normalize_path(&found, workspace_hint);
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        items.push(normalized);
    }
    items
}

fn path_within_scope(path: &str, scope: &[String]) -> bool {
    let normalized = normalize_path(path, "");
    if normalized.is_empty() {
        return true;
    }
    for item in scope {
        if item == "." {
            return normalized != ".." && !normalized.starts_with("../");
        }
        if item.is_empty() {
            return true;
        }
        if normalized == *item || normalized.starts_with(&format!("{item}/")) {
            return true;
        }
    }
    false
}

fn build_issue(
    code: &str,
    summary: &str,
    tool_signature: &str,
    changed_files: &[String],
    input: &Input,
) -> Issue {
    let limited: Vec<String> = changed_files
        .iter()
        .take(MAX_CHANGED_FILES_PER_ISSUE)
        .cloned()
        .collect();
    Issue {
        code: normalize_issue_code(code),
        summary: summary.trim().to_owned(),
        tool_signature: normalize_value(tool_signature),
        changed_files: normalize_changed_file_summaries(&clone_string_slice(&limited), ""),
        round: input.current.round.max(0),
        step: input.current.step.max(0),
        detected_at: input.now,
    }
}

struct Detector {
    repeated_action_threshold: usize,
    repeated_failure_threshold: usize,
    no_progress_window: Duration,
}

impl Detector {
    fn new(contract: Option<&Contract>) -> Self {
        let mut window = DEFAULT_CHECKPOINT_INTERVAL;
        if let Some(contract) = contract
            && !contract.checkpoint_interval.is_zero()
        {
            window = contract.checkpoint_interval;
        }
        Self {
            repeated_action_threshold: DEFAULT_REPEATED_ACTION_THRESHOLD,
            repeated_failure_threshold: DEFAULT_REPEATED_FAILURE_THRESHOLD,
            no_progress_window: window,
        }
    }

    fn scope_drift(&self, input: &Input) -> Option<Issue> {
        let contract = input.contract.as_ref()?;
        let scope = scope_matchers(&contract.scope, &contract.workspace_hint);
        if scope.is_empty() {
            return None;
        }
        let mut outside = Vec::new();
        for file in current_changed_files(input) {
            if file.is_empty() || path_within_scope(&file, &scope) {
                continue;
            }
            outside.push(file);
            if outside.len() >= MAX_SCOPE_DRIFT_FILES {
                break;
            }
        }
        if outside.is_empty() {
            return None;
        }
        Some(build_issue(
            "scope_drift",
            "Changed files fall outside the delegated contract scope.",
            &input.tool_signature,
            &outside,
            input,
        ))
    }

    fn repeated_action(&self, input: &Input) -> Option<Issue> {
        let mut current = input.tool_signature.clone();
        if current.is_empty() {
            current = input
                .recent_tool_signatures
                .last()
                .cloned()
                .unwrap_or_default();
        }
        if current.is_empty() {
            return None;
        }
        if trailing_count(&input.recent_tool_signatures, &current) < self.repeated_action_threshold
        {
            return None;
        }
        Some(build_issue(
            "repeated_action",
            "Repeated tool action detected across consecutive checkpoints.",
            &current,
            &[],
            input,
        ))
    }

    fn repeated_failure(&self, input: &Input) -> Option<Issue> {
        if input.error_text.is_empty()
            || input.previous.is_none()
            || input.previous_error_text.is_empty()
            || input.error_text != input.previous_error_text
            || repeated_failure_count(input) < self.repeated_failure_threshold
            || has_recovery_strategy_change(input)
        {
            return None;
        }
        let code = classify_failure(&input.error_text);
        let summary = match code {
            "timeout" => "Repeated timeout detected without a changed recovery strategy.",
            "model_failure" => {
                "Repeated model failure detected without a changed recovery strategy."
            }
            _ => "Repeated tool failure detected without a changed recovery strategy.",
        };
        Some(build_issue(
            code,
            summary,
            &input.tool_signature,
            &current_changed_files(input),
            input,
        ))
    }

    fn no_progress(&self, input: &Input) -> Option<Issue> {
        let previous = input.previous.as_ref()?;
        if has_meaningful_progress(input) {
            return None;
        }
        let last = match (
            previous.effective_progress_at,
            input.current.effective_progress_at,
        ) {
            (None, current) => current,
            (Some(previous), Some(current)) if current > previous => Some(current),
            (Some(previous), _) => Some(previous),
        }?;
        let elapsed = input.now - last;
        if elapsed < time::Duration::try_from(self.no_progress_window).ok()? {
            return None;
        }
        Some(build_issue(
            "no_progress",
            "No meaningful progress was observed within the checkpoint window.",
            &input.tool_signature,
            &current_changed_files(input),
            input,
        ))
    }

    fn missing_evidence(&self, input: &Input) -> Option<Issue> {
        if !input.claimed_completion || has_output_evidence(input) {
            return None;
        }
        if input
            .contract
            .as_ref()
            .is_some_and(|contract| has_done_criteria_evidence(contract, input))
        {
            return None;
        }
        Some(build_issue(
            "missing_evidence",
            "Worker claimed completion without output or done-criteria evidence.",
            &input.tool_signature,
            &current_changed_files(input),
            input,
        ))
    }
}

/// The first problem the checkpoint shows, if any.
pub fn detect_checkpoint_issue(input: Input) -> Option<Issue> {
    let input = normalize_input(input);
    let detector = Detector::new(input.contract.as_ref());
    detector
        .scope_drift(&input)
        .or_else(|| detector.repeated_action(&input))
        .or_else(|| detector.repeated_failure(&input))
        .or_else(|| detector.no_progress(&input))
        .or_else(|| detector.missing_evidence(&input))
}
