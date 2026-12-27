//! What the model is told when a step inside a Write or PatchEdit got no
//! answer from the editor (Go `hidden_edit_exec_recovery.go`). The texts say
//! only what is known: before the write was sent the file is unchanged; after
//! it, nobody can tell.

/// The exec being recovered, as far as the texts need it.
#[derive(Clone, Copy, Debug, Default)]
pub struct StalledExec<'a> {
    pub exec_kind: &'a str,
    pub exec_id: &'a str,
}

fn trailer(pending: StalledExec<'_>, reason: &str) -> String {
    format!(
        "[exec recovery] exec_kind={} exec_id={} reason={}",
        pending.exec_kind.trim(),
        pending.exec_id.trim(),
        reason.trim()
    )
}

/// The editor never answered the read before the edit: the write was never
/// sent, so the file is unchanged.
pub fn not_dispatched_payload(
    tool_name: &str,
    path: &str,
    pending: StalledExec<'_>,
    reason: &str,
) -> String {
    [
        format!(
            "{tool_name} failed: the editor client never answered the pre-edit read of {}, so the write was never sent and the file is unchanged.",
            path.trim()
        ),
        "This is an editor/transport failure. It does not mean the edit was rejected, and it does not mean the file is missing.".to_string(),
        format!(
            "Retry the {tool_name} once. If it fails the same way again, fall back to the Shell tool to inspect and modify the file."
        ),
        trailer(pending, reason),
    ]
    .join("\n")
}

/// The write was sent but never confirmed: it may or may not have landed.
pub fn unknown_outcome_payload(
    tool_name: &str,
    path: &str,
    pending: StalledExec<'_>,
    reason: &str,
) -> String {
    let path = path.trim();
    [
        format!("{tool_name} outcome UNKNOWN: the editor client never confirmed the write of {path}."),
        "The write had already been dispatched to the editor, so the file may or may not have been modified. Do NOT assume it succeeded, and do NOT assume it was skipped.".to_string(),
        format!(
            "Use the Read tool on {path} to see the current contents, then redo the edit only if the change is missing."
        ),
        trailer(pending, reason),
    ]
    .join("\n")
}
