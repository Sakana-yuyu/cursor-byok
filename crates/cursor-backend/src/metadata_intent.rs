//! What a metadata message from the client leads to (Go
//! `handleMetadataIntent`), as a list of what to write and do.

use cursor_proto::agent::v1::AgentMode;

use crate::cancel::metadata_entry;
use crate::entries::{
    SOURCE_CLIENT, TaskCompletion, background_shell_action_entry, background_subagent_action_entry,
    background_task_completion_entries, mode_alias, mode_change_entry, mode_entry,
};
use crate::history::HistoryEntry;
use serde_json::json;

/// What the message said and what the turn knows.
#[derive(Clone, Debug, Default)]
pub struct Facts<'a> {
    pub kind: &'a str,
    pub starts_run: bool,
    pub has_explicit_mode: bool,
    pub mode: AgentMode,
    /// Where the mode change came from, as recorded.
    pub mode_source: &'a str,
    pub turn_seq: i64,
    pub request_id: &'a str,
    /// The conversation has been set up, so there is a history to write to.
    pub checkpoint_initialized: bool,
    /// The tool call a shell the client backgrounded was for, and whether
    /// this is the first time it was said.
    pub background_shell: Option<(&'a str, bool)>,
    pub background_subagent: Option<(&'a str, bool)>,
    pub completions: &'a [Option<TaskCompletion<'a>>],
    pub current_model_call_id: &'a str,
}

/// What to do about the message.
#[derive(Debug, Default)]
pub struct Plan {
    /// The turn's mode becomes this.
    pub set_mode: Option<AgentMode>,
    /// The conversation file is told its mode.
    pub conversation_mode: Option<&'static str>,
    pub entries: Vec<HistoryEntry>,
    /// The summary is carried forward from this model call, then the
    /// checkpoint is published (only after an explicit mode).
    pub carry_forward_model_call_id: Option<String>,
    pub publish_checkpoint: bool,
}

/// What a metadata message leads to; an error text for a mode that cannot
/// be named.
pub fn plan(facts: &Facts<'_>) -> Result<Plan, String> {
    let mut plan = Plan::default();
    if !facts.checkpoint_initialized {
        // Nothing to write to yet: the mode is still noted.
        if facts.has_explicit_mode {
            plan.set_mode = Some(facts.mode);
        }
        return Ok(plan);
    }
    plan.entries.push(metadata_entry(
        facts.turn_seq,
        facts.request_id,
        "metadata",
        &json!({"kind": facts.kind, "starts_run": facts.starts_run}),
    ));
    if let Some((id, true)) = facts.background_shell
        && !id.is_empty()
    {
        plan.entries.push(background_shell_action_entry(
            facts.turn_seq,
            facts.request_id,
            id,
            SOURCE_CLIENT,
        ));
    }
    if let Some((id, true)) = facts.background_subagent
        && !id.is_empty()
    {
        plan.entries.push(background_subagent_action_entry(
            facts.turn_seq,
            facts.request_id,
            id,
            SOURCE_CLIENT,
        ));
    }
    plan.entries.extend(background_task_completion_entries(
        facts.turn_seq,
        facts.request_id,
        facts.completions,
    ));
    if facts.has_explicit_mode {
        let alias = mode_alias(facts.mode)
            .ok_or_else(|| format!("unsupported mode alias: {}", facts.mode.as_str_name()))?;
        let entry = mode_entry(
            facts.turn_seq,
            facts.request_id,
            facts.mode,
            true,
            facts.mode_source,
        )
        .ok_or_else(|| format!("unsupported mode alias: {}", facts.mode.as_str_name()))?;
        plan.entries.push(entry);
        plan.entries.push(mode_change_entry(
            facts.turn_seq,
            facts.request_id,
            facts.mode,
        ));
        plan.set_mode = Some(facts.mode);
        plan.conversation_mode = Some(alias);
        let model_call_id = facts.current_model_call_id.trim();
        if !model_call_id.is_empty() {
            plan.carry_forward_model_call_id = Some(model_call_id.to_owned());
        }
        plan.publish_checkpoint = true;
    }
    Ok(plan)
}
