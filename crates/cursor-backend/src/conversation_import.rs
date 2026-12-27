//! Importing the conversation state a client sends (Go
//! `backend/forwarder/conversation_import.go`): the replay messages and
//! runtime state of the imported turns become history entries, and the
//! conversation file picks up the imported turn ids and token details.
//!
//! The disk-KV read is a seam — the blobs live on the client's machine.

use std::collections::HashMap;

use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use serde_json::{Value, json};

use crate::history::{ConversationFile, HistoryEntry};
use crate::imported_blobs::{
    BlobStore, DiskKvReader, decode_imported_turn, decode_replay_blob_items,
    enrich_imported_blobs_from_disk, imported_blob_turn_messages, imported_turn_ids,
    imported_turns_nested_refs, resolve_or_inline, restore_imported_replay_user_messages,
};
use crate::model::types::Message;
use crate::replay_normalize::{
    filter_internal_prompt_context_replay, filter_legacy_plain_write_replay,
    normalize_replay_message_sequence,
};
use crate::replay_projection::has_replayable_reasoning;

/// The message as Go's `json.Marshal(modeladapter.Message)` writes it:
/// `role` and `content` always, everything else only when it carries
/// something.
pub fn model_message_json(message: &Message) -> Value {
    let mut out = json!({
        "role": message.role,
        "content": message.content,
    });
    if !message.content_parts.is_empty() {
        out["content_parts"] = message
            .content_parts
            .iter()
            .map(|part| {
                let mut part_json = json!({ "type": part.part_type });
                if !part.text.is_empty() {
                    part_json["text"] = part.text.clone().into();
                }
                if let Some(image) = part.image.as_ref() {
                    let mut image_json = json!({});
                    if !image.mime_type.is_empty() {
                        image_json["mime_type"] = image.mime_type.clone().into();
                    }
                    if !image.path.is_empty() {
                        image_json["path"] = image.path.clone().into();
                    }
                    if !image.data.is_empty() {
                        image_json["data"] = base64_encode_bytes(&image.data).into();
                    }
                    part_json["image"] = image_json;
                }
                part_json
            })
            .collect();
    }
    if !message.reasoning_content.is_empty() {
        out["reasoning_content"] = message.reasoning_content.clone().into();
    }
    if !message.reasoning_signature.is_empty() {
        out["reasoning_signature"] = message.reasoning_signature.clone().into();
    }
    if !message.reasoning_signature_source.is_empty() {
        out["reasoning_signature_source"] = message.reasoning_signature_source.clone().into();
    }
    if !message.openai_responses_reasoning_id.is_empty() {
        out["openai_responses_reasoning_id"] = message.openai_responses_reasoning_id.clone().into();
    }
    if !message.openai_responses_reasoning_status.is_empty() {
        out["openai_responses_reasoning_status"] =
            message.openai_responses_reasoning_status.clone().into();
    }
    if !message.openai_responses_reasoning_summary.is_null() {
        out["openai_responses_reasoning_summary"] =
            message.openai_responses_reasoning_summary.clone();
    }
    if !message.tool_calls.is_empty() {
        out["tool_calls"] = message
            .tool_calls
            .iter()
            .map(|call| {
                let mut call_json = json!({
                    "id": call.id,
                    "type": call.call_type,
                    "function": {
                        "name": call.function.name,
                        "arguments": call.function.arguments,
                    },
                });
                if call.index != 0 {
                    call_json["index"] = call.index.into();
                }
                if !call.openai_responses_id.is_empty() {
                    call_json["openai_responses_id"] = call.openai_responses_id.clone().into();
                }
                if !call.openai_responses_call_id.is_empty() {
                    call_json["openai_responses_call_id"] =
                        call.openai_responses_call_id.clone().into();
                }
                if !call.openai_responses_status.is_empty() {
                    call_json["openai_responses_status"] =
                        call.openai_responses_status.clone().into();
                }
                call_json
            })
            .collect();
    }
    if !message.tool_call_id.is_empty() {
        out["tool_call_id"] = message.tool_call_id.clone().into();
    }
    if !message.name.is_empty() {
        out["name"] = message.name.clone().into();
    }
    out
}

/// Go `newModelMessageEntry`: role required, some content required, the
/// payload is `{"message": …}`.
pub fn new_model_message_entry(
    turn_seq: i64,
    request_id: &str,
    message: &Message,
) -> Result<Option<HistoryEntry>, String> {
    let role = message.role.trim().to_owned();
    if role.is_empty() {
        return Ok(None);
    }
    if message.content.trim().is_empty()
        && message.content_parts.is_empty()
        && message.tool_calls.is_empty()
        && message.tool_call_id.trim().is_empty()
        && !has_replayable_reasoning(
            &message.reasoning_content,
            &message.reasoning_signature,
            &message.reasoning_signature_source,
        )
        && message.openai_responses_reasoning_summary.is_null()
    {
        return Ok(None);
    }
    let payload = json!({ "message": model_message_json(message) });
    let raw = serde_json::to_string(&payload)
        .map_err(|error| format!("encode imported model message context: {error}"))?;
    Ok(Some(HistoryEntry {
        seq: 0,
        turn_seq,
        request_id: request_id.trim().to_owned(),
        role,
        kind: "model_message".to_owned(),
        tool_call_id: String::new(),
        parent_tool_call_id: String::new(),
        payload: serde_json::value::RawValue::from_string(raw).ok(),
        created_at: crate::history::Timestamp::now(),
    }))
}

/// The registry as the payload carries it: trimmed keys, the id falling
/// back to its key (Go `clonePlanRegistryEntries`).
pub fn clone_plan_registry_entries(
    items: &HashMap<String, agent::PlanRegistryEntry>,
) -> HashMap<String, agent::PlanRegistryEntry> {
    let mut cloned = HashMap::with_capacity(items.len());
    for (key, item) in items {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let mut entry = agent::PlanRegistryEntry {
            id: item.id.trim().to_owned(),
            path: item.path.trim().to_owned(),
        };
        if entry.id.is_empty() {
            entry.id = key.to_owned();
        }
        cloned.insert(key.to_owned(), entry);
    }
    cloned
}

/// The runtime-state payload of an imported state (Go
/// `runtimeStatePayloadFromConversationState`): plan text, the registry,
/// the todos. `(payload_json, present)`.
pub fn runtime_state_payload_from_conversation_state(
    state: &agent::ConversationStateStructure,
    blobs: &BlobStore,
) -> Result<(Value, bool), String> {
    let mut plan_text = String::new();
    if let Some(raw_plan) = state.plan.as_deref().filter(|raw| !raw.is_empty()) {
        let plan = agent::ConversationPlan::decode(resolve_or_inline(blobs, raw_plan).as_slice())
            .map_err(|error| format!("decode imported plan: {error}"))?;
        plan_text = plan.plan.trim().to_owned();
    }
    let plans = clone_plan_registry_entries(&state.plans);
    let mut todos: Vec<agent::TodoItem> = Vec::new();
    for raw in &state.todos {
        if raw.is_empty() {
            continue;
        }
        let item = agent::TodoItem::decode(resolve_or_inline(blobs, raw).as_slice())
            .map_err(|error| format!("decode imported todo: {error}"))?;
        todos.push(item);
    }
    let present = !plan_text.trim().is_empty() || !plans.is_empty() || !todos.is_empty();
    let mut payload = json!({});
    if !plan_text.trim().is_empty() {
        payload["plan_text"] = plan_text.into();
    }
    if !plans.is_empty() {
        let mut map = serde_json::Map::new();
        for (key, entry) in &plans {
            map.insert(key.clone(), json!({"id": entry.id, "path": entry.path}));
        }
        payload["plans"] = Value::Object(map);
    }
    if !todos.is_empty() {
        payload["todos"] = todos
            .iter()
            .map(|todo| {
                json!({
                    "id": todo.id,
                    "content": todo.content,
                    "status": todo.status,
                    "created_at": todo.created_at,
                    "updated_at": todo.updated_at,
                    "dependencies": todo.dependencies,
                })
            })
            .collect();
    }
    Ok((payload, present))
}

/// The imported summary text (Go `importedConversationStateSummary`).
pub fn imported_conversation_state_summary(
    state: &agent::ConversationStateStructure,
    blobs: &BlobStore,
) -> Result<(String, bool), String> {
    let Some(raw_summary) = state.summary.as_deref().filter(|raw| !raw.is_empty()) else {
        return Ok((String::new(), false));
    };
    let item = agent::ConversationSummary::decode(resolve_or_inline(blobs, raw_summary).as_slice())
        .map_err(|error| format!("decode imported summary: {error}"))?;
    let text = item.summary.trim().to_owned();
    Ok((text.clone(), !text.is_empty()))
}

/// The replay messages of an imported state (Go
/// `importedConversationStateModelMessages`).
pub fn imported_conversation_state_model_messages(
    state: &agent::ConversationStateStructure,
    mut blobs: BlobStore,
    read_disk: &DiskKvReader<'_>,
) -> Result<Vec<Message>, String> {
    if !state.root_prompt_messages_json.is_empty() {
        let (decoded, _skipped) =
            decode_replay_blob_items(&state.root_prompt_messages_json, blobs.clone(), read_disk);
        // Two layers of references hydrate before the user messages can
        // be restored.
        blobs = enrich_imported_blobs_from_disk(blobs, &state.turns, read_disk);
        let nested = imported_turns_nested_refs(&state.turns, &blobs);
        blobs = enrich_imported_blobs_from_disk(blobs, &nested, read_disk);
        let mut decoded = decoded;
        restore_imported_replay_user_messages(&mut decoded, &state.turns, &blobs);
        let decoded = filter_legacy_plain_write_replay(&decoded);
        let decoded = filter_internal_prompt_context_replay(&decoded);
        return Ok(normalize_replay_message_sequence(&decoded));
    }
    if state.summary.as_deref().is_some_and(|raw| !raw.is_empty()) {
        return Ok(Vec::new());
    }
    if state.turns.is_empty() {
        return Ok(Vec::new());
    }
    blobs = enrich_imported_blobs_from_disk(blobs, &state.turns, read_disk);
    let nested = imported_turns_nested_refs(&state.turns, &blobs);
    blobs = enrich_imported_blobs_from_disk(blobs, &nested, read_disk);
    let mut messages = Vec::with_capacity(state.turns.len() * 2);
    for raw_turn in &state.turns {
        if raw_turn.is_empty() {
            continue;
        }
        let (turn, missing) = decode_imported_turn(raw_turn, &blobs)?;
        if turn.is_none() && missing.is_some() {
            continue;
        }
        let Some(turn) = turn else {
            continue;
        };
        messages.extend(imported_blob_turn_messages(&turn, &blobs)?);
    }
    Ok(normalize_replay_message_sequence(&messages))
}

/// Go `importConversationState`: the entries an imported state becomes,
/// with the conversation file picking up the token details, the
/// imported turn ids and the next turn sequence floor.
pub fn import_conversation_state(
    item: &mut ConversationFile,
    state: Option<&agent::ConversationStateStructure>,
    prefetched_blobs: &[agent::PreFetchedBlob],
    read_disk: &DiskKvReader<'_>,
) -> Result<Vec<HistoryEntry>, String> {
    let Some(state) = state else {
        return Ok(Vec::new());
    };
    let mut blobs = crate::imported_blobs::new_imported_blob_store(prefetched_blobs)?;
    blobs = enrich_imported_blobs_from_disk(blobs, &state.root_prompt_messages_json, read_disk);
    blobs = enrich_imported_blobs_from_disk(blobs, &state.turns, read_disk);
    {
        let mut refs: Vec<Vec<u8>> = Vec::new();
        for raw in [state.summary.as_ref(), state.plan.as_ref()]
            .into_iter()
            .flatten()
        {
            refs.push(raw.clone());
        }
        refs.extend(state.todos.iter().cloned());
        blobs = enrich_imported_blobs_from_disk(blobs, &refs, read_disk);
    }
    let imported_ids = imported_turn_ids(&state.turns, &blobs)?;
    item.token_details_used_tokens = state
        .token_details
        .as_ref()
        .map(|details| details.used_tokens)
        .unwrap_or(0);
    item.imported_turn_ids = imported_ids;
    let minimum_next = item.imported_turn_ids.len() as i64 + 1;
    if item.next_turn_seq < minimum_next {
        item.next_turn_seq = minimum_next;
    }
    let mut entries: Vec<HistoryEntry> = Vec::with_capacity(2);
    let messages = imported_conversation_state_model_messages(state, blobs.clone(), read_disk)?;
    for message in &messages {
        if let Some(entry) = new_model_message_entry(0, "", message)? {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        let (summary, ok) = imported_conversation_state_summary(state, &blobs)?;
        if ok {
            let payload = json!({
                "summary": summary.trim(),
                "trigger": "imported_conversation_state",
            });
            let raw = serde_json::to_string(&payload)
                .map_err(|error| format!("encode imported summary context: {error}"))?;
            entries.push(HistoryEntry {
                seq: 0,
                turn_seq: 0,
                request_id: String::new(),
                role: "system".to_owned(),
                kind: "compacted_summary".to_owned(),
                tool_call_id: String::new(),
                parent_tool_call_id: String::new(),
                payload: serde_json::value::RawValue::from_string(raw).ok(),
                created_at: crate::history::Timestamp::now(),
            });
        }
    }
    let (runtime_state, ok) = runtime_state_payload_from_conversation_state(state, &blobs)?;
    if ok {
        let raw = serde_json::to_string(&runtime_state)
            .map_err(|error| format!("encode imported runtime state context: {error}"))?;
        entries.push(HistoryEntry {
            seq: 0,
            turn_seq: 0,
            request_id: String::new(),
            role: "system".to_owned(),
            kind: "runtime_state".to_owned(),
            tool_call_id: String::new(),
            parent_tool_call_id: String::new(),
            payload: serde_json::value::RawValue::from_string(raw).ok(),
            created_at: crate::history::Timestamp::now(),
        });
    }
    Ok(entries)
}

/// Base64 the way Go's encoding/json marshals a byte slice.
fn base64_encode_bytes(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}
