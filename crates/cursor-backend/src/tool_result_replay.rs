//! How much of a tool's result goes back to the model.
//!
//! A result can be far larger than the model needs. What is sent is cut
//! down by tool: the middle of a shell's output goes, a picture's bytes go,
//! an edit's result shrinks to its diff. The canonical history is never
//! touched; this is only the view the model gets.
//!
//! Not ported: the line diff Go computes for an edit result that carries
//! full file contents but no diff; it falls back to the plain size limit.

use serde_json::{Map, Value};

use crate::model::go_json;

const KIB: usize = 1024;
const READ_LIMIT: usize = 64 * KIB;
const SHELL_LIMIT: usize = 128 * KIB;
const SHELL_STREAM_LIMIT: usize = 16 * KIB;
const SHELL_INTERLEAVED_LIMIT: usize = 32 * KIB;
const GREP_LIMIT: usize = 32 * KIB;
const EDIT_LIMIT: usize = 32 * KIB;
const PATCH_EDIT_LIMIT: usize = 4 * KIB;
const WEB_FETCH_LIMIT: usize = 32 * KIB;
const WEB_SEARCH_LIMIT: usize = 16 * KIB;
const MCP_LIMIT: usize = 32 * KIB;
const TASK_LIMIT: usize = 64 * KIB;

/// A stale result bigger than this is cut harder.
const STALE_THRESHOLD: usize = 8 * KIB;
const STALE_LIMIT: usize = 4 * KIB;

fn limit_for(tool_name: &str) -> Option<usize> {
    Some(match tool_name.trim() {
        "GenerateImage" => WEB_SEARCH_LIMIT,
        "Read" => READ_LIMIT,
        "Shell" => SHELL_LIMIT,
        "Grep" | "Ls" => GREP_LIMIT,
        "PatchEdit" | "PatchEditLines" | "PatchEditSpan" => PATCH_EDIT_LIMIT,
        "Edit" | "Write" => EDIT_LIMIT,
        "WebFetch" => WEB_FETCH_LIMIT,
        "WebSearch" => WEB_SEARCH_LIMIT,
        "CallMcpTool" | "FetchMcpResource" | "ListMcpResources" => MCP_LIMIT,
        "Task" => TASK_LIMIT,
        _ => return None,
    })
}

fn patch_edit_limit(tool_name: &str) -> usize {
    match tool_name.trim() {
        "PatchEdit" | "PatchEditLines" | "PatchEditSpan" => PATCH_EDIT_LIMIT,
        _ => EDIT_LIMIT,
    }
}

fn prefix(text: &str, limit: usize) -> &str {
    if limit == 0 {
        return "";
    }
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn suffix(text: &str, limit: usize) -> &str {
    if limit == 0 {
        return "";
    }
    if text.len() <= limit {
        return text;
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The text cut to `limit` bytes with a note of what was dropped from the end.
pub fn truncate_text(tool_name: &str, text: &str, limit: usize) -> String {
    if limit == 0 || text.len() <= limit {
        return text.trim().to_string();
    }
    let original = text.len();
    let note = |shown: usize| {
        format!(
            "\n\n[truncated: {tool_name} result exceeded {limit} bytes; showing {shown} of {original} bytes]"
        )
    };
    let mut notice = note(limit);
    loop {
        if limit <= notice.len() {
            return prefix(text, limit).to_string();
        }
        let kept = prefix(text, limit - notice.len());
        let next = note(kept.len());
        let output = format!("{}{next}", kept.trim_end_matches('\n'));
        if output.len() <= limit || next == notice {
            return output;
        }
        notice = next;
    }
}

fn head_ratio(tool_name: &str) -> usize {
    let name = tool_name.trim();
    match name {
        "Read" | "Grep" | "WebSearch" | "WebFetch" => 70,
        _ if name == "Shell" || name.starts_with("Shell ") => 25,
        _ => 50,
    }
}

/// The text cut to `limit` bytes with the middle dropped.
pub fn truncate_text_middle(tool_name: &str, text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if text.len() <= limit {
        return text.to_string();
    }
    let original = text.len();
    let note = |shown: usize| {
        format!(
            "\n\n[truncated: {tool_name} result exceeded {limit} bytes; omitted middle; showing {shown} of {original} bytes]\n\n"
        )
    };
    let mut notice = note(limit);
    loop {
        if limit <= notice.len() {
            return prefix(text, limit).to_string();
        }
        let keep = limit - notice.len();
        let mut head_limit = (keep * head_ratio(tool_name) / 100).max(1);
        let mut head = prefix(text, head_limit);
        if head.is_empty() {
            // Not even one character fits: all the room goes to the tail.
            head_limit = 0;
            head = "";
        }
        let tail = suffix(text, keep - head_limit);
        let next = note(head.len() + tail.len());
        let output = format!("{head}{next}{tail}");
        if output.len() <= limit || next == notice {
            return output;
        }
        notice = next;
    }
}

fn is_empty_payload(trimmed: &str) -> bool {
    trimmed.is_empty() || trimmed == "{}" || trimmed == "null"
}

fn compact_image_payload(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if let Value::String(text) = child
                    && (key == "image_data" || key == "imageData")
                {
                    *child = Value::String(format!(
                        "[base64 image data omitted from replay; bytes={}]",
                        text.trim().len()
                    ));
                    changed = true;
                    continue;
                }
                if compact_image_payload(child) {
                    changed = true;
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if compact_image_payload(child) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn compact_generate_image(tool_name: &str, content: &str, result_text: &str) -> Option<String> {
    if tool_name.trim() != "GenerateImage" {
        return None;
    }
    let fallback = result_text.trim();
    let trimmed = content.trim();
    if is_empty_payload(trimmed) {
        return (!fallback.is_empty()).then(|| fallback.to_string());
    }
    let Ok(mut payload) = serde_json::from_str::<Value>(trimmed) else {
        if fallback.is_empty() {
            return Some(truncate_text("GenerateImage", trimmed, WEB_SEARCH_LIMIT));
        }
        return Some(fallback.to_string());
    };
    if compact_image_payload(&mut payload) {
        return Some(go_json::encode(&payload));
    }
    if !fallback.is_empty() {
        return Some(fallback.to_string());
    }
    Some(trimmed.to_string())
}

fn compact_shell_fields(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if let Value::String(text) = child {
                    let limit_and_name = match key.as_str() {
                        "stdout" | "stderr" => Some((format!("Shell {key}"), SHELL_STREAM_LIMIT)),
                        "interleaved_output" | "interleavedOutput" => Some((
                            "Shell interleaved output".to_string(),
                            SHELL_INTERLEAVED_LIMIT,
                        )),
                        _ => None,
                    };
                    if let Some((name, limit)) = limit_and_name {
                        let next = truncate_text_middle(&name, text, limit);
                        if next != *text {
                            *child = Value::String(next);
                            changed = true;
                        }
                        continue;
                    }
                }
                if compact_shell_fields(child) {
                    changed = true;
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if compact_shell_fields(child) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn compact_shell(tool_name: &str, content: &str) -> Option<String> {
    if tool_name.trim() != "Shell" {
        return None;
    }
    let trimmed = content.trim();
    if is_empty_payload(trimmed) {
        return None;
    }
    let mut payload = serde_json::from_str::<Value>(trimmed).ok()?;
    compact_shell_fields(&mut payload).then(|| go_json::encode(&payload))
}

fn is_edit_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.trim(),
        "PatchEdit" | "PatchEditLines" | "PatchEditSpan" | "Edit" | "Write"
    )
}

/// The first of the keys whose value is a string; that string, even if empty.
fn first_json_text(payload: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(text)) = payload.get(*key) {
            return text.clone();
        }
    }
    String::new()
}

pub(crate) fn compact_edit(tool_name: &str, content: &str) -> Option<String> {
    if !is_edit_tool(tool_name) {
        return None;
    }
    let trimmed = content.trim();
    if is_empty_payload(trimmed) {
        return None;
    }
    let Value::Object(payload) = serde_json::from_str::<Value>(trimmed).ok()? else {
        return None;
    };
    let Some(Value::Object(success)) = payload.get("success") else {
        return None;
    };
    let mut diff = first_json_text(success, &["diff_string", "diffString"]);
    let mut after = String::new();
    if diff.is_empty() {
        let before = first_json_text(
            success,
            &["before_full_file_content", "beforeFullFileContent"],
        );
        after = first_json_text(
            success,
            &["after_full_file_content", "afterFullFileContent"],
        );
        if !before.is_empty() {
            diff = crate::edit_diff::compute_edit_diff(&before, &after).0;
        }
    }
    if !diff.is_empty() {
        let name = match tool_name.trim() {
            "" => "PatchEdit",
            name => name,
        };
        let diff = truncate_text(name, &diff, patch_edit_limit(tool_name));
        let mut inner = Map::new();
        inner.insert("diff_string".into(), Value::String(diff));
        let mut outer = Map::new();
        outer.insert("success".into(), Value::Object(inner));
        return Some(go_json::encode(&Value::Object(outer)));
    }
    if after.is_empty() {
        return None;
    }
    let name = match tool_name.trim() {
        "" => "Write",
        name => name,
    };
    let after = truncate_text(name, &after, patch_edit_limit(tool_name));
    let mut inner = Map::new();
    inner.insert("after_full_file_content".into(), Value::String(after));
    let mut outer = Map::new();
    outer.insert("success".into(), Value::Object(inner));
    Some(go_json::encode(&Value::Object(outer)))
}

fn compact_historical_edit_error(tool_name: &str, content: &str) -> Option<String> {
    if !is_edit_tool(tool_name) {
        return None;
    }
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Value::Object(payload) = serde_json::from_str::<Value>(trimmed).ok()? else {
        return None;
    };
    let Some(Value::Object(error)) = payload.get("error") else {
        return None;
    };
    if first_json_text(error, &["error", "modelVisibleError"]).is_empty() {
        return None;
    }
    Some(
        "{\"error\":{\"error\":\"historical edit error omitted from replay; re-read the file before editing\"}}"
            .to_string(),
    )
}

fn compact_historical_ls(tool_name: &str, content: &str, result_text: &str) -> Option<String> {
    if tool_name.trim() != "Ls" {
        return None;
    }
    const NOTICE: &str = "[历史 Ls 目录树已从 provider 回放中省略；如需精确内容请重新调用 Ls]";
    let fallback = result_text.trim();
    if !fallback.is_empty() {
        return Some(format!("{fallback}\n\n{NOTICE}"));
    }
    let (path, files) = ls_replay_summary(content)?;
    Some(format!("ls success path={path} files={files}\n\n{NOTICE}"))
}

/// `lsResultDirectoryRoot`: the tree a success or a timeout carries.
fn ls_result_root(
    result: &cursor_proto::agent::v1::LsResult,
) -> Option<&cursor_proto::agent::v1::LsDirectoryTreeNode> {
    use cursor_proto::agent::v1::ls_result::Result;
    match result.result.as_ref()? {
        Result::Success(success) => success.directory_tree_root.as_ref(),
        Result::Timeout(timeout) => timeout.directory_tree_root.as_ref(),
        _ => None,
    }
}

/// `projectedLsFileCount`: the declared count when positive, else the tree
/// walked recursively.
fn ls_file_count(root: &cursor_proto::agent::v1::LsDirectoryTreeNode) -> i64 {
    if root.num_files > 0 {
        return i64::from(root.num_files);
    }
    let mut count = root.children_files.len() as i64;
    for child in &root.children_dirs {
        count += ls_file_count(child);
    }
    count
}

fn decode_protojson<M: prost::Message + prost::Name + Default>(text: &str) -> Result<M, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    cursor_proto::from_json::<M>(value).map_err(|error| error.to_string())
}

/// `projectedLsReplaySummary`: the path and file count of a stored Ls
/// result, whether it is wrapped in a tool call or bare. The tool-call
/// shape answers the args' path first, the root's absolute path after.
fn ls_replay_summary(content: &str) -> Option<(String, i64)> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(tool_call) = decode_protojson::<cursor_proto::agent::v1::ToolCall>(trimmed) {
        use cursor_proto::agent::v1::tool_call::Tool as Kind;
        if let Some(Kind::LsToolCall(ls)) = tool_call.tool {
            let args_path = ls
                .args
                .as_ref()
                .map(|args| args.path.trim().to_owned())
                .unwrap_or_default();
            if let Some(result) = ls.result.as_ref()
                && let Some(root) = ls_result_root(result)
            {
                let path = if args_path.is_empty() {
                    root.abs_path.trim().to_owned()
                } else {
                    args_path
                };
                if !path.is_empty() {
                    return Some((path, ls_file_count(root)));
                }
            }
        }
    }
    let result = decode_protojson::<cursor_proto::agent::v1::LsResult>(trimmed).ok()?;
    let root = ls_result_root(&result)?;
    let path = root.abs_path.trim();
    if path.is_empty() {
        return None;
    }
    Some((path.to_owned(), ls_file_count(root)))
}

/// What the model is shown of a tool's result. `from_stored_call` is for a
/// result read back from a stored tool call, `historical` for one that is no
/// longer from the current turn.
pub fn limit_result(
    tool_name: &str,
    content: &str,
    result_text: &str,
    from_stored_call: bool,
    historical: bool,
) -> String {
    if let Some(compacted) = compact_generate_image(tool_name, content, result_text) {
        return compacted;
    }
    let mut content = content.to_string();
    let mut from_stored_call = from_stored_call;
    if historical && let Some(compacted) = compact_historical_edit_error(tool_name, &content) {
        content = compacted;
        from_stored_call = false;
    }
    if let Some(compacted) = compact_edit(tool_name, &content) {
        content = compacted;
        from_stored_call = false;
    }
    if let Some(compacted) = compact_shell(tool_name, &content) {
        content = compacted;
        from_stored_call = false;
    }
    if historical
        && content.len() > STALE_THRESHOLD
        && let Some(compacted) = compact_historical_ls(tool_name, &content, result_text)
    {
        content = compacted;
        from_stored_call = false;
    }
    let Some(mut limit) = limit_for(tool_name) else {
        return content.trim().to_string();
    };
    let stale = historical && limit > STALE_LIMIT && content.len() > STALE_THRESHOLD;
    if stale {
        limit = STALE_LIMIT;
    }
    let content = content.trim();
    if content.len() <= limit {
        return content.to_string();
    }
    let fallback_with_notice = |what: &str| {
        let fallback = result_text.trim();
        let notice = format!("[{what}: stored ToolCall result exceeded {limit} bytes]");
        if fallback.is_empty() {
            notice
        } else {
            format!("{fallback}\n\n{notice}")
        }
    };
    if stale {
        if from_stored_call {
            return truncate_text_middle(
                tool_name,
                &fallback_with_notice("stale tool result replay shortened"),
                limit,
            );
        }
        return truncate_text_middle(tool_name, content, limit);
    }
    if from_stored_call {
        return truncate_text(
            tool_name,
            &fallback_with_notice("tool result replay truncated"),
            limit,
        );
    }
    truncate_text(tool_name, content, limit)
}

// ------------------------------------------------------ active-turn budget

/// `activeTurnEmergencyReplayLimit`: the size an active-turn result is
/// first cut to when the compiled prompt is over budget.
pub const ACTIVE_TURN_EMERGENCY_REPLAY_LIMIT: usize = 4 * KIB;

/// `activeTurnToolResultCompactionStats`: what the emergency projection did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveTurnCompactionStats {
    pub before_tokens: i64,
    pub after_tokens: i64,
    pub shortened_results: i32,
    pub omitted_results: i32,
    pub latest_tool_call_id: String,
}

/// `compactActiveTurnToolResultsForBudget`: an emergency provider-view
/// projection. The canonical conversation is never touched and the newest
/// completed tool result is preserved; older results of the active turn
/// are first middle-truncated to the emergency limit, then replaced by a
/// minimal omission notice, until the estimate fits the budget. The third
/// return is whether the projection ends within budget.
pub fn compact_active_turn_tool_results_for_budget(
    conversation: Option<&crate::history::ConversationFile>,
    compiled: &crate::model::types::StreamRequest,
    budget_tokens: i64,
) -> (
    crate::model::types::StreamRequest,
    ActiveTurnCompactionStats,
    bool,
) {
    let mut stats = ActiveTurnCompactionStats {
        before_tokens: crate::compaction::estimate_prompt_tokens(
            &compiled.messages,
            &compiled.tools,
        ),
        ..Default::default()
    };
    stats.after_tokens = stats.before_tokens;
    let fits = |tokens: i64| tokens <= budget_tokens;
    if conversation.is_none() || budget_tokens <= 0 || fits(stats.before_tokens) {
        let done = fits(stats.before_tokens);
        return (compiled.clone(), stats, done);
    }
    let conversation = conversation.unwrap();
    let mut turn_seq = conversation.current_turn_seq;
    if turn_seq <= 0 {
        turn_seq = conversation.next_turn_seq - 1;
    }
    let request_id = conversation.current_request_id.trim();
    let latest_tool_call_id = crate::compaction_entries::latest_completed_tool_call_id(
        &conversation.entries,
        turn_seq,
        request_id,
    );
    stats.latest_tool_call_id = latest_tool_call_id.clone();
    if turn_seq <= 0 || request_id.is_empty() || latest_tool_call_id.is_empty() {
        return (compiled.clone(), stats, false);
    }
    let mut current_tool_call_ids = std::collections::HashSet::new();
    for entry in &conversation.entries {
        if entry.turn_seq != turn_seq
            || entry.request_id.trim() != request_id
            || entry.kind.trim() != "tool_result"
        {
            continue;
        }
        let id = crate::compaction_entries::entry_tool_call_id(entry);
        if !id.is_empty() {
            current_tool_call_ids.insert(id);
        }
    }
    if current_tool_call_ids.len() < 2 {
        return (compiled.clone(), stats, false);
    }

    let mut projected = compiled.clone();
    // The active turn is the newest replay suffix. Selecting the last
    // provider message for each id prevents an older turn that reused an
    // id from being rewritten by this emergency projection.
    let mut last_index_by_id: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(current_tool_call_ids.len());
    for (index, message) in projected.messages.iter().enumerate() {
        let id = message.tool_call_id.trim();
        if message.role.trim() != "tool" || id.is_empty() {
            continue;
        }
        if current_tool_call_ids.contains(id) {
            last_index_by_id.insert(id.to_owned(), index);
        }
    }
    struct Candidate {
        index: usize,
        original_bytes: usize,
        tool_name: String,
        tool_call_id: String,
    }
    let mut candidates = Vec::with_capacity(current_tool_call_ids.len().saturating_sub(1));
    for (index, message) in projected.messages.iter().enumerate() {
        let id = message.tool_call_id.trim();
        if id.is_empty() || id == latest_tool_call_id {
            continue;
        }
        // Go's map read yields zero for an id never seen as a tool message;
        // index zero is the system prompt's seat, never a candidate's.
        if last_index_by_id.get(id).copied().unwrap_or(0) != index {
            continue;
        }
        candidates.push(Candidate {
            index,
            original_bytes: message.content.len(),
            tool_name: match message.name.trim() {
                "" => "tool".to_owned(),
                name => name.to_owned(),
            },
            tool_call_id: id.to_owned(),
        });
    }
    let lowered_stable = |projected: &mut crate::model::types::StreamRequest, index: usize| {
        if (index as i64) < projected.stable_message_count {
            projected.stable_message_count = index as i64;
        }
    };
    for candidate in &candidates {
        let message = &mut projected.messages[candidate.index];
        if message.content.len() <= ACTIVE_TURN_EMERGENCY_REPLAY_LIMIT {
            continue;
        }
        message.content = truncate_text_middle(
            &candidate.tool_name,
            &message.content.clone(),
            ACTIVE_TURN_EMERGENCY_REPLAY_LIMIT,
        );
        lowered_stable(&mut projected, candidate.index);
        stats.shortened_results += 1;
        stats.after_tokens =
            crate::compaction::estimate_prompt_tokens(&projected.messages, &projected.tools);
        if fits(stats.after_tokens) {
            return (projected, stats, true);
        }
    }
    for candidate in &candidates {
        let minimal = format!(
            "[{} result omitted from the active-turn provider view after exceeding the context budget; tool_call_id={} original_bytes={} original result remains in canonical history]",
            candidate.tool_name, candidate.tool_call_id, candidate.original_bytes
        );
        let message = &mut projected.messages[candidate.index];
        if message.content == minimal {
            continue;
        }
        message.content = minimal;
        lowered_stable(&mut projected, candidate.index);
        stats.omitted_results += 1;
        stats.after_tokens =
            crate::compaction::estimate_prompt_tokens(&projected.messages, &projected.tools);
        if fits(stats.after_tokens) {
            return (projected, stats, true);
        }
    }
    stats.after_tokens =
        crate::compaction::estimate_prompt_tokens(&projected.messages, &projected.tools);
    let done = fits(stats.after_tokens);
    (projected, stats, done)
}
