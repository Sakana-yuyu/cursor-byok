//! How a replayed message sequence is normalized before it becomes the
//! prompt (Go `backend/forwarder/projector.go`'s pure replay half).
//!
//! Providers see batches, fragments and legacy shapes in stored history;
//! this is the chain that merges assistant tool-call continuations,
//! coalesces interleaved tool batches back together, trims calls that
//! never got their result, and filters the tool shapes providers must
//! never see again.

use crate::model::types::Message;
use crate::replay_projection::has_replayable_reasoning;

/// The reminder the todo-state tool injects (Go
/// `todoSectionReminderMessage`) — the internal-context filter matches
/// on it.
pub const TODO_SECTION_REMINDER_MESSAGE: &str = "<system_reminder>\nYou are currently under the todo section, be sure to track tasks and do not forget to update.\n</system_reminder>";

/// Go `normalizeReplayMessageSequence`: merge, suppress, coalesce, trim.
pub fn normalize_replay_message_sequence(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut normalized: Vec<Message> = Vec::with_capacity(messages.len());
    for item in messages {
        let message = item.clone();
        if merge_replay_assistant_tool_calls(&mut normalized, &message) {
            continue;
        }
        normalized.push(message);
    }
    let normalized = filter_provider_suppressed_tool_replay_messages(&normalized);
    let normalized = coalesce_interleaved_replay_tool_batches(&normalized);
    trim_replay_dangling_assistant_tool_calls(&normalized)
}

/// Go `mergeReplayAssistantToolCalls`: a tool-calling assistant
/// continuation merges into the one before it, re-indexing the calls.
pub fn merge_replay_assistant_tool_calls(messages: &mut [Message], message: &Message) -> bool {
    let Some(last) = messages.last_mut() else {
        return false;
    };
    if !can_merge_replay_assistant_tool_calls(last, message) {
        return false;
    }
    let start_index = last.tool_calls.len() as i64;
    for (index, tool_call) in message.tool_calls.iter().enumerate() {
        let mut item = tool_call.clone();
        item.index = start_index + index as i64;
        last.tool_calls.push(item);
    }
    last.reasoning_content =
        merge_replay_reasoning(&last.reasoning_content, &message.reasoning_content);
    merge_replay_reasoning_metadata(last, message);
    true
}

/// Go `canMergeReplayAssistantToolCalls`.
fn can_merge_replay_assistant_tool_calls(last: &Message, current: &Message) -> bool {
    if last.role.trim() != "assistant" || current.role.trim() != "assistant" {
        return false;
    }
    if last.tool_calls.is_empty() || current.tool_calls.is_empty() {
        return false;
    }
    if !last.tool_call_id.trim().is_empty() || !last.name.trim().is_empty() {
        return false;
    }
    if !current.tool_call_id.trim().is_empty() || !current.name.trim().is_empty() {
        return false;
    }
    current.content.trim().is_empty() && current.content_parts.is_empty()
}

/// Go `mergeReplayReasoning`: equal or empty halves collapse, different
/// ones join with a blank line.
pub fn merge_replay_reasoning(left: &str, right: &str) -> String {
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() {
        return right.to_owned();
    }
    if right.is_empty() || right == left {
        return left.to_owned();
    }
    format!("{left}\n\n{right}")
}

/// Two different signatures cannot both be true: the merge keeps nothing
/// (Go `mergeReplayReasoningSignature`).
fn merge_replay_reasoning_signature(left: &str, right: &str) -> String {
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() {
        return right.to_owned();
    }
    if right.is_empty() || right == left {
        return left.to_owned();
    }
    String::new()
}

fn merge_replay_reasoning_signature_source(left: &str, right: &str) -> String {
    merge_replay_reasoning_signature(left, right)
}

/// Go `mergeReplayReasoningMetadata`: the signature decides which
/// reasoning metadata survives the merge.
fn merge_replay_reasoning_metadata(last: &mut Message, current: &Message) {
    let left_signature = last.reasoning_signature.trim().to_owned();
    let right_signature = current.reasoning_signature.trim().to_owned();
    let merged = merge_replay_reasoning_signature(&left_signature, &right_signature);
    last.reasoning_signature = merged.clone();
    if merged.is_empty() {
        last.reasoning_signature_source = String::new();
        last.openai_responses_reasoning_id = String::new();
        last.openai_responses_reasoning_status = String::new();
        last.openai_responses_reasoning_summary = serde_json::Value::Null;
        return;
    }
    if left_signature.is_empty() && !right_signature.is_empty() {
        last.reasoning_signature_source = current.reasoning_signature_source.trim().to_owned();
        last.openai_responses_reasoning_id = current.openai_responses_reasoning_id.clone();
        last.openai_responses_reasoning_status = current.openai_responses_reasoning_status.clone();
        last.openai_responses_reasoning_summary =
            current.openai_responses_reasoning_summary.clone();
        return;
    }
    if left_signature == right_signature {
        last.reasoning_signature_source = merge_replay_reasoning_signature_source(
            &last.reasoning_signature_source,
            &current.reasoning_signature_source,
        );
        if last.openai_responses_reasoning_id.trim().is_empty() {
            last.openai_responses_reasoning_id = current.openai_responses_reasoning_id.clone();
        }
        if last.openai_responses_reasoning_status.trim().is_empty() {
            last.openai_responses_reasoning_status =
                current.openai_responses_reasoning_status.clone();
        }
        if last.openai_responses_reasoning_summary.is_null() {
            last.openai_responses_reasoning_summary =
                current.openai_responses_reasoning_summary.clone();
        }
    }
}

/// The batch a tool call id belongs to: the `namespace::` prefix, or the
/// `tc_<batch>_` segment (Go `replayToolCallGroupID`).
pub fn replay_tool_call_group_id(tool_call_id: &str) -> String {
    let trimmed = tool_call_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((namespace, _)) = trimmed.split_once("::") {
        return namespace.trim().to_owned();
    }
    if trimmed.starts_with("tc_") {
        let parts: Vec<&str> = trimmed.splitn(3, '_').collect();
        if parts.len() >= 2 && !parts[1].trim().is_empty() {
            return format!("tc_{}", parts[1].trim());
        }
    }
    String::new()
}

/// The group of an assistant message's tool calls — empty when the calls
/// do not all share one (Go `replayAssistantToolGroupID`).
fn replay_assistant_tool_group_id(message: &Message) -> String {
    if message.role.trim() != "assistant" || message.tool_calls.is_empty() {
        return String::new();
    }
    let mut group = String::new();
    for tool_call in &message.tool_calls {
        let next = replay_tool_call_group_id(&tool_call.id);
        if next.is_empty() {
            return String::new();
        }
        if group.is_empty() {
            group = next;
            continue;
        }
        if group != next {
            return String::new();
        }
    }
    group
}

/// Go `coalesceInterleavedReplayToolBatches`: provider streams can
/// interleave tool results, further calls of the same batch, and plain
/// assistant text; the batch is reassembled so every result sits right
/// behind its call.
pub fn coalesce_interleaved_replay_tool_batches(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut normalized: Vec<Message> = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        let message = messages[index].clone();
        let group_id = replay_assistant_tool_group_id(&message);
        if group_id.is_empty() {
            normalized.push(message);
            index += 1;
            continue;
        }

        let mut batch = message.clone();
        let mut tool_results: std::collections::HashMap<String, Message> =
            std::collections::HashMap::new();
        let mut tool_result_order: Vec<String> = Vec::new();
        let mut deferred: Vec<Message> = Vec::new();
        let mut changed = false;
        let mut next_index = index + 1;
        while next_index < messages.len() {
            let next = messages[next_index].clone();
            if next.role.trim() == "tool"
                && replay_tool_call_group_id(&next.tool_call_id) == group_id
            {
                let tool_call_id = next.tool_call_id.trim().to_owned();
                if !tool_results.contains_key(&tool_call_id) {
                    tool_result_order.push(tool_call_id.clone());
                }
                tool_results.insert(tool_call_id, next);
                changed = true;
                next_index += 1;
                continue;
            }
            if replay_assistant_tool_group_id(&next) == group_id
                && can_merge_replay_assistant_tool_calls(&batch, &next)
            {
                let start_index = batch.tool_calls.len() as i64;
                for (tool_index, tool_call) in next.tool_calls.iter().enumerate() {
                    let mut item = tool_call.clone();
                    item.index = start_index + tool_index as i64;
                    batch.tool_calls.push(item);
                }
                batch.reasoning_content =
                    merge_replay_reasoning(&batch.reasoning_content, &next.reasoning_content);
                merge_replay_reasoning_metadata(&mut batch, &next);
                changed = true;
                next_index += 1;
                continue;
            }
            // Ordinary assistant text inside the batch is deferred behind
            // the results so a dangling output is not left orphaned.
            if next.role.trim() == "assistant" && next.tool_calls.is_empty() {
                deferred.push(next);
                next_index += 1;
                continue;
            }
            break;
        }

        if !changed {
            normalized.push(message);
            index += 1;
            continue;
        }
        let mut emitted: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut ordered_results: Vec<Message> = Vec::new();
        for tool_call in &batch.tool_calls {
            let tool_call_id = tool_call.id.trim().to_owned();
            if let Some(result) = tool_results.get(&tool_call_id) {
                ordered_results.push(result.clone());
                emitted.insert(tool_call_id);
            }
        }
        normalized.push(batch);
        normalized.extend(ordered_results);
        for tool_call_id in &tool_result_order {
            if emitted.contains(tool_call_id) {
                continue;
            }
            if let Some(result) = tool_results.get(tool_call_id) {
                normalized.push(result.clone());
            }
        }
        normalized.extend(deferred);
        index = next_index;
    }
    normalized
}

/// Go `trimReplayDanglingAssistantToolCalls`: a call without its result
/// is dropped; a message left with nothing at all is dropped too.
pub fn trim_replay_dangling_assistant_tool_calls(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut trimmed: Vec<Message> = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        let mut message = messages[index].clone();
        if message.role.trim() != "assistant" || message.tool_calls.is_empty() {
            trimmed.push(message);
            index += 1;
            continue;
        }

        let mut end = index + 1;
        let mut responded: std::collections::HashSet<String> = std::collections::HashSet::new();
        while end < messages.len() && messages[end].role.trim() == "tool" {
            let tool_call_id = messages[end].tool_call_id.trim().to_owned();
            if !tool_call_id.is_empty() {
                responded.insert(tool_call_id);
            }
            end += 1;
        }

        let mut next_tool_calls = Vec::with_capacity(message.tool_calls.len());
        let mut allowed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for tool_call in &message.tool_calls {
            let tool_call_id = tool_call.id.trim().to_owned();
            if !responded.contains(&tool_call_id) {
                continue;
            }
            let mut item = tool_call.clone();
            item.index = next_tool_calls.len() as i64;
            next_tool_calls.push(item);
            allowed.insert(tool_call_id);
        }

        if !next_tool_calls.is_empty() {
            message.tool_calls = next_tool_calls;
            trimmed.push(message);
            for tool_message in &messages[index + 1..end] {
                if !allowed.contains(tool_message.tool_call_id.trim()) {
                    continue;
                }
                trimmed.push(tool_message.clone());
            }
        } else if !message.content.trim().is_empty()
            || !message.content_parts.is_empty()
            || has_replayable_reasoning(
                &message.reasoning_content,
                &message.reasoning_signature,
                &message.reasoning_signature_source,
            )
        {
            message.tool_calls = Vec::new();
            trimmed.push(message);
        }
        index = end;
    }
    trimmed
}

/// Tools a provider must never see replayed (Go
/// `isProviderPromptReplaySuppressedToolName`).
pub fn is_provider_prompt_replay_suppressed_tool_name(tool_name: &str) -> bool {
    tool_name.trim() == "GenerateImage"
}

/// Go `filterProviderSuppressedToolReplayMessages`: suppressed calls and
/// their results leave the replay.
pub fn filter_provider_suppressed_tool_replay_messages(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut filtered: Vec<Message> = Vec::with_capacity(messages.len());
    let mut skipped_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in messages {
        let mut message = item.clone();
        if message.role.trim() == "assistant" && !message.tool_calls.is_empty() {
            let mut next_tool_calls = Vec::with_capacity(message.tool_calls.len());
            for tool_call in &message.tool_calls {
                if is_provider_prompt_replay_suppressed_tool_name(&tool_call.function.name) {
                    let id = tool_call.id.trim();
                    if !id.is_empty() {
                        skipped_ids.insert(id.to_owned());
                    }
                    continue;
                }
                let mut call = tool_call.clone();
                call.index = next_tool_calls.len() as i64;
                next_tool_calls.push(call);
            }
            if next_tool_calls.is_empty()
                && message.content.trim().is_empty()
                && message.content_parts.is_empty()
                && !has_replayable_reasoning(
                    &message.reasoning_content,
                    &message.reasoning_signature,
                    &message.reasoning_signature_source,
                )
            {
                continue;
            }
            message.tool_calls = next_tool_calls;
            filtered.push(message);
            continue;
        }
        if message.role.trim() == "tool" {
            if skipped_ids.contains(message.tool_call_id.trim()) {
                continue;
            }
            if is_provider_prompt_replay_suppressed_tool_name(&message.name) {
                continue;
            }
        }
        filtered.push(message);
    }
    filtered
}

/// A legacy Write call with empty args — a no-op the new client never
/// produces (Go `isLegacyPlainWriteToolCall`).
pub fn is_legacy_plain_write_tool_call(name: &str, arguments: &str) -> bool {
    if name.trim() != "Write" {
        return false;
    }
    let args = arguments.trim();
    args.is_empty() || args == "{}" || args == "null"
}

/// Go `filterLegacyPlainWriteReplay`.
pub fn filter_legacy_plain_write_replay(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut filtered: Vec<Message> = Vec::with_capacity(messages.len());
    let mut skipped_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in messages {
        let mut message = item.clone();
        if message.role.trim() == "assistant" && !message.tool_calls.is_empty() {
            let mut next_tool_calls = Vec::with_capacity(message.tool_calls.len());
            for tool_call in &message.tool_calls {
                if is_legacy_plain_write_tool_call(
                    &tool_call.function.name,
                    &tool_call.function.arguments,
                ) {
                    skipped_ids.insert(tool_call.id.trim().to_owned());
                    continue;
                }
                next_tool_calls.push(tool_call.clone());
            }
            if next_tool_calls.is_empty()
                && message.content.trim().is_empty()
                && !has_replayable_reasoning(
                    &message.reasoning_content,
                    &message.reasoning_signature,
                    &message.reasoning_signature_source,
                )
            {
                continue;
            }
            message.tool_calls = next_tool_calls;
            filtered.push(message);
            continue;
        }
        if message.role.trim() == "tool" && skipped_ids.contains(message.tool_call_id.trim()) {
            continue;
        }
        filtered.push(message);
    }
    filtered
}

/// The content shapes that mark an internal prompt-context message (Go
/// `isInternalPromptContextContent`).
pub fn is_internal_prompt_context_content(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed == TODO_SECTION_REMINDER_MESSAGE.trim() {
        return true;
    }
    trimmed.starts_with("<system_reminder>")
        && trimmed.ends_with("</system_reminder>")
        && trimmed.contains("You recently successfully edited ")
        && trimmed.contains("latest source of truth is the most recent successful")
}

/// Go `isInternalPromptContextReplayMessage`.
pub fn is_internal_prompt_context_replay_message(message: &Message) -> bool {
    if message.role.trim() != "user" {
        return false;
    }
    if !message.name.trim().is_empty()
        || !message.tool_call_id.trim().is_empty()
        || !message.tool_calls.is_empty()
        || !message.content_parts.is_empty()
    {
        return false;
    }
    if !message.reasoning_content.trim().is_empty()
        || !message.reasoning_signature.trim().is_empty()
    {
        return false;
    }
    is_internal_prompt_context_content(&message.content)
}

/// Go `filterInternalPromptContextReplay`.
pub fn filter_internal_prompt_context_replay(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    messages
        .iter()
        .filter(|message| !is_internal_prompt_context_replay_message(message))
        .cloned()
        .collect()
}

/// Tool results worth keeping in a checkpoint replay (Go
/// `shouldPersistToolResultName`).
pub fn should_persist_tool_result_name(tool_name: &str) -> bool {
    matches!(
        tool_name.trim(),
        "PatchEdit" | "PatchEditLines" | "PatchEditSpan" | "Edit" | "Write" | "GenerateImage"
    )
}

/// Go `filterCheckpointPersistentToolReplay`: only the persistent-edit
/// tool calls survive into a checkpoint.
pub fn filter_checkpoint_persistent_tool_replay(messages: &[Message]) -> Vec<Message> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut filtered: Vec<Message> = Vec::with_capacity(messages.len());
    let mut skipped_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in messages {
        let mut message = item.clone();
        if message.role.trim() == "assistant" && !message.tool_calls.is_empty() {
            let mut next_tool_calls = Vec::with_capacity(message.tool_calls.len());
            for tool_call in &message.tool_calls {
                if !should_persist_tool_result_name(&tool_call.function.name) {
                    skipped_ids.insert(tool_call.id.trim().to_owned());
                    continue;
                }
                next_tool_calls.push(tool_call.clone());
            }
            if next_tool_calls.is_empty()
                && message.content.trim().is_empty()
                && !has_replayable_reasoning(
                    &message.reasoning_content,
                    &message.reasoning_signature,
                    &message.reasoning_signature_source,
                )
            {
                continue;
            }
            message.tool_calls = next_tool_calls;
            filtered.push(message);
            continue;
        }
        if message.role.trim() == "tool" && skipped_ids.contains(message.tool_call_id.trim()) {
            continue;
        }
        filtered.push(message);
    }
    filtered
}
