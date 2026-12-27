//! Agent operations console: list, inspect, and export sanitized agent runs (Go `internal/agentops`).

use std::path::Path;

use cursor_backend::history::ConversationFileStore;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunSummary {
    pub conversation_id: String,
    pub mode: String,
    pub model_id: String,
    pub status: String,
    pub turn_count: i64,
    pub entry_count: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunDetail {
    pub summary: AgentRunSummary,
    pub entries: Vec<serde_json::Value>,
}

pub fn list_runs(history_root: &Path, limit: usize) -> Vec<AgentRunSummary> {
    let store = ConversationFileStore::new(history_root);
    let Ok(ids) = store.list_ids() else {
        return Vec::new();
    };
    let cap = if limit == 0 { 100 } else { limit };
    ids.into_iter()
        .take(cap)
        .filter_map(|id| store.load(&id).ok().flatten())
        .map(|c| AgentRunSummary {
            conversation_id: c.conversation_id,
            mode: c.mode,
            model_id: c
                .last_provider_call
                .as_ref()
                .map(|p| p.model.clone())
                .unwrap_or_default(),
            status: c.current_loop_status,
            turn_count: c.next_turn_seq.saturating_sub(1),
            entry_count: c.entries.len(),
            updated_at: c.updated_at.0.to_string(),
        })
        .collect()
}

pub fn get_run(history_root: &Path, conversation_id: &str) -> Result<AgentRunDetail, String> {
    let store = ConversationFileStore::new(history_root);
    let conv = store
        .load(conversation_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("conversation not found: {conversation_id}"))?;
    let summary = AgentRunSummary {
        conversation_id: conv.conversation_id.clone(),
        mode: conv.mode.clone(),
        model_id: conv
            .last_provider_call
            .as_ref()
            .map(|p| p.model.clone())
            .unwrap_or_default(),
        status: conv.current_loop_status.clone(),
        turn_count: conv.next_turn_seq.saturating_sub(1),
        entry_count: conv.entries.len(),
        updated_at: conv.updated_at.0.to_string(),
    };
    let entries = conv
        .entries
        .iter()
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    Ok(AgentRunDetail { summary, entries })
}

pub fn export_sanitized_report(
    history_root: &Path,
    conversation_id: &str,
) -> Result<String, String> {
    let detail = get_run(history_root, conversation_id)?;
    let raw = serde_json::to_string_pretty(&detail).map_err(|e| e.to_string())?;
    Ok(cursor_backend::delegation_sanitize::sanitize_text(&raw, ""))
}
