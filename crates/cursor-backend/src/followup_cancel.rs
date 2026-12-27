//! Delegations that outlive the turn that started them (Go
//! `followup_cancel.go`): which cancels send them to the background, what
//! the model is told about them, and how their late results come back into
//! the history. The pure parts only.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::entries::{prompt_context_entry, wrap_system_reminder};
use crate::go_decode::members;
use crate::history::HistoryEntry;
use crate::model::go_json;
use crate::readonly_shell::decode_args_map;
use crate::runtime_summary::metadata;
use crate::shell_circuit::lower;

pub const BACKGROUNDED_SOURCE: &str = "backgrounded_delegation_result";
pub const BACKGROUNDED_METADATA_TYPE: &str = "backgrounded_delegation_result";
pub const STREAM_STATE_BACKGROUNDED: &str = "backgrounded";

/// Whether a cancel is a new message pushing out the running turn. Only
/// these send delegations to the background; a stop cancels them at once.
pub fn is_follow_up_cancel_reason(reason: &str) -> bool {
    matches!(
        crate::skill_store::go_lower(reason.trim()).as_str(),
        "new_message_submitted" | "replaced_by_new_turn"
    )
}

/// Whether a pending exec has been moved to the background.
pub fn is_backgrounded_pending_exec(stream_state: &str) -> bool {
    stream_state.trim() == STREAM_STATE_BACKGROUNDED
}

pub fn is_delegation_exec_kind(exec_kind: &str) -> bool {
    matches!(exec_kind.trim(), "subagent" | "delegation_aggregate")
}

/// What the task asked for: its `description`, else its `prompt`.
pub fn description_from_args(args_json: &str) -> String {
    let Ok(args) = decode_args_map(args_json) else {
        return String::new();
    };
    for key in ["description", "prompt"] {
        if let Some(Value::String(text)) = args.get(key) {
            return text.trim().to_owned();
        }
    }
    String::new()
}

/// The result handed to the model in place of the task's own.
pub fn task_tool_result_payload(args_json: &str) -> String {
    let mut payload = Map::new();
    payload.insert("status".into(), STREAM_STATE_BACKGROUNDED.into());
    payload.insert(
        "detail".into(),
        "该委派任务已转入后台继续运行，因为当前回合被新消息取代。任务完成后，结果会作为后台任务结果回到本会话，不要重新派发同一个任务。".into(),
    );
    let description = description_from_args(args_json);
    if !description.is_empty() {
        payload.insert("description".into(), description.into());
    }
    go_json::encode(&Value::Object(payload))
}

fn text_of(map: &Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    }
}

/// What the model is told when a backgrounded task has ended.
pub fn replay_text(values: &Map<String, Value>) -> String {
    let description = text_of(values, "description");
    let mut status = text_of(values, "status");
    let result = text_of(values, "result");
    if status.is_empty() {
        status = "completed".into();
    }
    let title = if description.is_empty() {
        text_of(values, "tool_call_id")
    } else {
        description
    };
    let mut text = format!("此前转入后台继续运行的委派任务已结束（状态：{status}）。");
    if !title.is_empty() {
        text.push_str(&format!("任务：{title}。"));
    }
    if !result.is_empty() {
        text.push_str("\n结果：\n");
        text.push_str(&result);
    }
    wrap_system_reminder(&text)
}

/// A worker of an aggregate, as far as the replay text goes.
pub struct Task<'a> {
    pub model_id: &'a str,
    pub model_group_id: &'a str,
    pub task_id: &'a str,
    pub status: &'a str,
    pub output: &'a str,
    pub error: &'a str,
}

/// The text of an aggregate's late result, one block per worker.
pub fn aggregate_replay_text(tasks: &[Task], raw_payload: &str) -> String {
    if tasks.is_empty() {
        return raw_payload.trim().to_owned();
    }
    let parts: Vec<String> = tasks
        .iter()
        .map(|task| {
            let label = [task.model_id, task.model_group_id, task.task_id]
                .into_iter()
                .map(str::trim)
                .find(|text| !text.is_empty())
                .unwrap_or("worker");
            let mut segment = format!("[{}] {label}", task.status.trim());
            if !task.output.trim().is_empty() {
                segment.push('\n');
                segment.push_str(task.output.trim());
            }
            if !task.error.trim().is_empty() {
                segment.push_str("\n错误：");
                segment.push_str(task.error.trim());
            }
            segment
        })
        .collect();
    parts.join("\n\n")
}

/// The `source` and `content_hash` of a prompt-context payload, read the
/// way Go reads its struct: a wrong type in any field means nothing.
fn prompt_context(entry: &HistoryEntry) -> Option<(String, String)> {
    let raw = entry.payload.as_deref()?.get();
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::Null => return Some((String::new(), String::new())),
        Value::Object(_) => {}
        _ => return None,
    }
    let (mut source, mut hash) = (String::new(), String::new());
    let mut failed = false;
    for (name, value) in members(raw) {
        let value: Value = serde_json::from_str(value.get()).ok()?;
        let slot = match lower(&name).as_str() {
            "source" => Some(&mut source),
            "content_hash" => Some(&mut hash),
            "role" | "content" => None,
            _ => continue,
        };
        match (value, slot) {
            (Value::String(text), Some(slot)) => *slot = text,
            (Value::String(_) | Value::Null, None) | (Value::Null, _) => {}
            _ => failed = true,
        }
    }
    (!failed).then_some((source, hash))
}

/// The hash of an already replayed backgrounded result, if the entry is
/// one.
pub fn replayed_content_hash(entry: &HistoryEntry) -> Option<String> {
    if entry.kind.trim() != "prompt_context" {
        return None;
    }
    let (source, hash) = prompt_context(entry)?;
    (source.trim() == BACKGROUNDED_SOURCE).then(|| hash.trim().to_owned())
}

/// The results of backgrounded tasks that the history keeps as metadata but
/// has not yet shown the model, as prompt-context entries for a new turn.
pub fn pending_entries(
    entries: &[HistoryEntry],
    request_id: &str,
    turn_seq: i64,
) -> Vec<HistoryEntry> {
    if turn_seq <= 0 {
        return Vec::new();
    }
    let mut replayed: HashSet<String> = HashSet::new();
    let mut pending: Vec<String> = Vec::new();
    for entry in entries {
        match entry.kind.trim() {
            "prompt_context" => {
                let Some((source, hash)) = prompt_context(entry) else {
                    continue;
                };
                if source.trim() == BACKGROUNDED_SOURCE {
                    replayed.insert(hash.trim().to_owned());
                }
            }
            "metadata" => {
                let Some((kind, value)) = metadata(entry) else {
                    continue;
                };
                if kind.trim() == BACKGROUNDED_METADATA_TYPE {
                    pending.push(replay_text(&value));
                }
            }
            _ => {}
        }
    }
    let mut result = Vec::new();
    for content in pending {
        let entry =
            prompt_context_entry(turn_seq, request_id, BACKGROUNDED_SOURCE, "user", &content);
        let hash = prompt_context(&entry)
            .map(|(_, hash)| hash)
            .unwrap_or_default();
        if !replayed.insert(hash.trim().to_owned()) {
            continue;
        }
        result.push(entry);
    }
    result
}
