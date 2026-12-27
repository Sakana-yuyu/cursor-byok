//! The final word for an exec that never answers (Go `exec_watchdog.go`):
//! how long each kind is given, and what the model is told when the answer
//! is made up for the client.

use std::time::Duration;

/// How long an ordinary exec is given from its last activity.
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The final fallback for subagents and delegation aggregates.
pub const LONG_RUNNING_EXEC_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The client's git diff handler is synchronous throughout: it answers in
/// seconds or throws, so a `git_diff` is not given the ordinary ten minutes.
pub const GIT_DIFF_EXEC_TIMEOUT: Duration = Duration::from_secs(45);
/// A native subagent whose watchdog goes off while the client has not
/// reported its end is given one more timeout rather than killed: the client
/// does not stream heartbeats for it, so the watchdog cannot tell a slow
/// subagent from a dead one.
pub const NATIVE_SUBAGENT_WATCHDOG_MAX_DEFERRALS: u32 = 1;

/// The reason of a `git_diff` recovery the client's closed transport caused:
/// the payload must not read like a timeout then.
pub const GIT_DIFF_TRANSPORT_CLOSED_REASON: &str = "transport_closed";

/// How long the kind of exec is given before its answer is made up (Go
/// `execTimeoutForKind`).
pub fn exec_timeout_for_kind(kind: &str) -> Duration {
    match kind.trim() {
        "subagent" | "delegation_aggregate" => LONG_RUNNING_EXEC_TIMEOUT,
        "git_diff" => GIT_DIFF_EXEC_TIMEOUT,
        _ => DEFAULT_EXEC_TIMEOUT,
    }
}

/// A duration the way Go prints one: `45s`, `10m0s`, `1h2m3s` — the timeout
/// is part of what the model is told, and the payload is compared byte for
/// byte with the Go service's.
pub fn go_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let rest = seconds % 60;
    if hours > 0 {
        format!("{hours}h{minutes}m{rest}s")
    } else if minutes > 0 {
        format!("{minutes}m{rest}s")
    } else {
        format!("{rest}s")
    }
}

/// What the model is told when an exec's answer is made up (Go
/// `buildSyntheticExecResultPayload`).
pub fn synthetic_payload(tool_name: &str, exec_kind: &str, exec_id: &str, reason: &str) -> String {
    let timeout = exec_timeout_for_kind(exec_kind);
    if exec_kind.trim() == "git_diff" {
        return git_diff_unavailable_payload(exec_id, reason, timeout);
    }
    let detail = format!(
        "[exec watchdog] {} timed out or lost terminal signal after {} (exec_id={}, reason={})",
        tool_name,
        go_duration(timeout),
        exec_id,
        reason
    );
    serde_json::json!({
        "status": "timeout",
        "detail": detail,
        "reason": reason,
        "exec_kind": exec_kind.trim(),
        "timeout": go_duration(timeout),
    })
    .to_string()
}

/// The made-up answer of a `git_diff` is not a timeout report: it must keep
/// the model from concluding nothing changed, and send it to the shell (Go
/// `buildGitDiffUnavailablePayload`).
fn git_diff_unavailable_payload(exec_id: &str, reason: &str, timeout: Duration) -> String {
    let lead = if reason.trim() == GIT_DIFF_TRANSPORT_CLOSED_REASON {
        "GitDiff unavailable: the editor client closed the git diff transport before sending any result, so this call carries no diff data at all.".to_owned()
    } else {
        format!(
            "GitDiff unavailable: the editor client returned no git diff response within {}, so this call carries no diff data at all.",
            go_duration(timeout)
        )
    };
    [
        lead,
        "This is an environment limitation, NOT a report that there are no changes: the working tree may well be dirty, and this result must not be used to conclude that nothing changed.".to_owned(),
        "Fall back to the Shell tool and run git yourself, e.g. `git status --porcelain` for the changed paths and `git diff` (or `git diff --stat` first when the diff may be large) for the contents. Base every conclusion about what changed on that output, and do not retry GitDiff with the same arguments.".to_owned(),
        format!("[exec watchdog] exec_id={} reason={}", exec_id.trim(), reason.trim()),
    ]
    .join("\n")
}
