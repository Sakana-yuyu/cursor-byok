//! The blob hydration of imported conversations (Go
//! `backend/forwarder/imported_blobs.go` and
//! `imported_replay_blobs.go`).
//!
//! Newer clients send `root_prompt_messages_json` and `turns` as 32-byte
//! content-addressed references; the bytes live in the client's local
//! disk KV. Hydration goes inline JSON → prefetched blobs → disk KV, and
//! one missing entry skips with a count instead of failing the turn.

use std::collections::HashMap;

use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use sha2::Digest as _;

use crate::model::types::{ContentPart, ImageContent, Message, ToolCall, ToolFunction};

/// The blob store: content-addressed bytes by their 32-byte id (Go
/// `importedBlobStore`).
pub type BlobStore = HashMap<Vec<u8>, Vec<u8>>;

/// Reads the client's local disk KV by hex ids (Go `readCursorDiskKVBlobs`,
/// variable in Go, a seam here).
pub type DiskKvReader<'a> = dyn Fn(&[String]) -> Result<HashMap<String, Vec<u8>>, String> + 'a;

/// A reader that finds nothing — the disk KV is unavailable off the
/// client's machine.
pub fn empty_disk_kv() -> impl Fn(&[String]) -> Result<HashMap<String, Vec<u8>>, String> {
    |_| Ok(HashMap::new())
}

/// The production reader: the client's own `state.vscdb` on this machine
/// (Go's concrete `cursor.ReadDiskKVBlobs`).
pub fn production_disk_kv() -> impl Fn(&[String]) -> Result<HashMap<String, Vec<u8>>, String> {
    |ids| cursor_platform::disk_kv::read_disk_kv_blobs(ids)
}

/// Go `newImportedBlobStore`: every prefetched blob id must be the
/// SHA-256 of its value.
pub fn new_imported_blob_store(items: &[agent::PreFetchedBlob]) -> Result<BlobStore, String> {
    if items.is_empty() {
        return Ok(BlobStore::new());
    }
    let mut store = BlobStore::with_capacity(items.len());
    for item in items {
        if item.id.is_empty() {
            continue;
        }
        if item.id.len() != 32 {
            return Err(format!(
                "prefetched blob id length {}, want {}",
                item.id.len(),
                32
            ));
        }
        let digest = sha2::Sha256::digest(&item.value);
        if digest.as_slice() != item.id.as_slice() {
            return Err(format!(
                "prefetched blob {} failed SHA-256 validation",
                hex_encode(&item.id)
            ));
        }
        store.insert(item.id.clone(), item.value.clone());
    }
    Ok(store)
}

/// Go's `%x` hex for error strings.
fn hex_encode(raw: &[u8]) -> String {
    raw.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Resolve a reference, copying like Go's append does.
pub fn resolve(store: &BlobStore, id: &[u8]) -> Option<Vec<u8>> {
    if id.is_empty() || store.is_empty() {
        return None;
    }
    store.get(id).cloned()
}

/// An old inline message can be exactly 32 bytes too; only a real hit
/// replaces it (Go `resolveOrInline`).
pub fn resolve_or_inline(store: &BlobStore, raw: &[u8]) -> Vec<u8> {
    resolve(store, raw).unwrap_or_else(|| raw.to_vec())
}

/// Hydrate the still-missing 32-byte references of `refs` from the
/// client disk KV (Go `enrichImportedBlobsFromDisk`). Read failures only
/// skip, they never fail the import.
pub fn enrich_imported_blobs_from_disk(
    mut store: BlobStore,
    refs: &[Vec<u8>],
    read_disk: &DiskKvReader<'_>,
) -> BlobStore {
    let mut ids: Vec<String> = Vec::new();
    for raw in refs {
        if raw.len() != 32 {
            continue;
        }
        if resolve(&store, raw).is_some() {
            continue;
        }
        ids.push(hex_encode(raw));
    }
    if ids.is_empty() {
        return store;
    }
    let Ok(values) = read_disk(&ids) else {
        return store;
    };
    for (id, value) in values {
        let Ok(raw) = hex_decode(&id.to_lowercase()) else {
            continue;
        };
        if raw.len() != 32 {
            continue;
        }
        store.insert(raw, value);
    }
    store
}

fn hex_decode(text: &str) -> Result<Vec<u8>, ()> {
    if !text.len().is_multiple_of(2) {
        return Err(());
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).map_err(|_| ()))
        .collect()
}

/// Go `decodeImportedTurn`: blob first, then inline; a bare 32-byte
/// reference that resolves nowhere is skipped with its id, anything else
/// undecodable is an error. Returns `(turn, missing_id)`.
pub fn decode_imported_turn(
    raw: &[u8],
    blobs: &BlobStore,
) -> Result<(Option<agent::ConversationTurnStructure>, Option<Vec<u8>>), String> {
    if let Some(data) = resolve(blobs, raw) {
        return match agent::ConversationTurnStructure::decode(data.as_slice()) {
            Ok(turn) if turn.turn.is_some() => Ok((Some(turn), None)),
            Ok(_) => Err(format!(
                "decode imported turn blob {}: turn payload is empty",
                hex_encode(raw)
            )),
            Err(error) => Err(format!(
                "decode imported turn blob {}: {error}",
                hex_encode(raw)
            )),
        };
    }
    if let Ok(turn) = agent::ConversationTurnStructure::decode(raw)
        && turn.turn.is_some()
    {
        return Ok((Some(turn), None));
    }
    if raw.len() == 32 {
        return Ok((None, Some(raw.to_vec())));
    }
    Err("decode imported inline turn".to_owned())
}

/// Whether a user message carries anything at all (Go
/// `hasKnownUserMessageContent`).
pub fn has_known_user_message_content(message: &agent::UserMessage) -> bool {
    !message.text.is_empty()
        || !message.message_id.is_empty()
        || message.selected_context.is_some()
        || message
            .rich_text
            .as_deref()
            .is_some_and(|text| !text.is_empty())
        || !message.conversation_state_blob_id.is_empty()
        || message
            .text_blob_id
            .as_ref()
            .is_some_and(|id| !id.is_empty())
        || message
            .rich_text_blob_id
            .as_ref()
            .is_some_and(|id| !id.is_empty())
}

/// Go `decodeImportedUserMessage`: resolve, then — for a 32-byte raw —
/// give the inline interpretation a chance before declaring the blob
/// missing.
pub fn decode_imported_user_message(
    raw: &[u8],
    blobs: &BlobStore,
) -> Result<agent::UserMessage, String> {
    let mut data = raw.to_vec();
    if let Some(resolved) = resolve(blobs, raw) {
        data = resolved;
    } else if raw.len() == 32 {
        if let Ok(candidate) = agent::UserMessage::decode(raw)
            && has_known_user_message_content(&candidate)
        {
            return Ok(candidate);
        }
        return Err(format!(
            "missing prefetched user message blob {}",
            hex_encode(raw)
        ));
    }
    agent::UserMessage::decode(data.as_slice())
        .map_err(|error| format!("decode imported turn user_message: {error}"))
}

/// Go `decodeImportedStep`.
pub fn decode_imported_step(
    raw: &[u8],
    blobs: &BlobStore,
) -> Result<agent::ConversationStep, String> {
    let mut data = raw.to_vec();
    if let Some(resolved) = resolve(blobs, raw) {
        data = resolved;
    } else if raw.len() == 32 {
        if let Ok(candidate) = agent::ConversationStep::decode(raw)
            && candidate.message.is_some()
        {
            return Ok(candidate);
        }
        return Err(format!(
            "missing prefetched conversation step blob {}",
            hex_encode(raw)
        ));
    }
    let step = agent::ConversationStep::decode(data.as_slice())
        .map_err(|error| format!("decode imported turn step: {error}"))?;
    if step.message.is_none() {
        return Err("decode imported turn step: payload is empty".to_owned());
    }
    Ok(step)
}

/// The replay messages of one imported turn (Go
/// `importedBlobTurnMessages`): missing user messages and steps skip
/// with a log, they never fail the turn.
pub fn imported_blob_turn_messages(
    turn: &agent::ConversationTurnStructure,
    blobs: &BlobStore,
) -> Result<Vec<Message>, String> {
    let Some(agent::conversation_turn_structure::Turn::AgentConversationTurn(agent_turn)) =
        turn.turn.as_ref()
    else {
        return Ok(Vec::new());
    };
    let mut messages = Vec::with_capacity(1 + agent_turn.steps.len());
    if !agent_turn.user_message.is_empty() {
        match decode_imported_user_message(&agent_turn.user_message, blobs) {
            Ok(user_message) => {
                if let Some(replay) = crate::prompt::user_message(&user_message) {
                    messages.push(replay);
                }
            }
            Err(_) => {
                // Go logs and skips.
            }
        }
    }
    for raw_step in &agent_turn.steps {
        if raw_step.is_empty() {
            continue;
        }
        let Ok(step) = decode_imported_step(raw_step, blobs) else {
            continue;
        };
        if let Some(replay) = crate::prompt::legacy_step_messages(&step) {
            messages.push(replay);
        }
    }
    Ok(messages)
}

/// The ids of the turns that could not be inlined (Go
/// `importedTurnIDs`).
pub fn imported_turn_ids(turns: &[Vec<u8>], blobs: &BlobStore) -> Result<Vec<Vec<u8>>, String> {
    let mut ids = Vec::with_capacity(turns.len());
    for raw in turns {
        if raw.is_empty() {
            continue;
        }
        let (_, id) = decode_imported_turn(raw, blobs)?;
        if let Some(id) = id
            && !id.is_empty()
        {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// The nested references of a decoded turn (Go `importedTurnNestedRefs`).
pub fn imported_turn_nested_refs(turn: &agent::ConversationTurnStructure) -> Vec<Vec<u8>> {
    let Some(agent::conversation_turn_structure::Turn::AgentConversationTurn(agent_turn)) =
        turn.turn.as_ref()
    else {
        return Vec::new();
    };
    let mut refs = Vec::with_capacity(1 + agent_turn.steps.len());
    if !agent_turn.user_message.is_empty() {
        refs.push(agent_turn.user_message.clone());
    }
    refs.extend(agent_turn.steps.iter().cloned());
    refs
}

/// Go `importedTurnsNestedRefs`: decode the batch and collect every
/// nested reference.
pub fn imported_turns_nested_refs(turns: &[Vec<u8>], blobs: &BlobStore) -> Vec<Vec<u8>> {
    let mut refs = Vec::new();
    for raw in turns {
        if raw.is_empty() {
            continue;
        }
        let Ok((Some(turn), _)) = decode_imported_turn(raw, blobs) else {
            continue;
        };
        refs.extend(imported_turn_nested_refs(&turn));
    }
    refs
}

/// Go `decodeReplayMessageJSON`: the replay shape of this repository —
/// a role plus at least one kind of content.
pub fn decode_replay_message_json(raw: &[u8]) -> Option<Message> {
    let trimmed = trim_bytes(raw);
    if trimmed.is_empty() || trimmed[0] != b'{' {
        return None;
    }
    let message: Message = serde_json::from_slice(trimmed).ok()?;
    if message.role.trim().is_empty() {
        return None;
    }
    if message.content.trim().is_empty()
        && message.content_parts.is_empty()
        && message.tool_calls.is_empty()
        && message.tool_call_id.trim().is_empty()
        && message.reasoning_content.trim().is_empty()
        && message.reasoning_signature.trim().is_empty()
        && message.openai_responses_reasoning_summary.is_null()
    {
        return None;
    }
    Some(message)
}

fn trim_bytes(raw: &[u8]) -> &[u8] {
    let start = raw.iter().position(|byte| !byte.is_ascii_whitespace());
    let Some(start) = start else {
        return &[];
    };
    let end = raw
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &raw[start..end]
}

/// The client-canonical part shape (`content` arrays of
/// reasoning/text/tool-call/tool-result).
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct CanonicalPart {
    #[serde(rename = "type")]
    part_type: String,
    text: String,
    signature: String,
    #[serde(rename = "toolCallId")]
    tool_call_id: String,
    #[serde(rename = "toolName")]
    tool_name: String,
    args: serde_json::Value,
    input: serde_json::Value,
    result: serde_json::Value,
    #[serde(rename = "mimeType")]
    mime_type: String,
    image: serde_json::Value,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct CanonicalBlobMessage {
    role: String,
    content: serde_json::Value,
    parts: Vec<CanonicalPart>,
}

/// Go `convertCanonicalBlobMessage`.
pub fn convert_canonical_blob_message(raw: &[u8]) -> Option<Message> {
    let trimmed = trim_bytes(raw);
    if trimmed.is_empty() || trimmed[0] != b'{' {
        return None;
    }
    let payload: CanonicalBlobMessage = serde_json::from_slice(trimmed).ok()?;
    let role = payload.role.trim().to_owned();
    if role.is_empty() {
        return None;
    }
    let mut parts = payload.parts;
    if parts.is_empty() && payload.content.is_array() {
        parts = serde_json::from_value(payload.content.clone()).ok()?;
    }
    if parts.is_empty() {
        // A plain string content is the replay shape already.
        let text = payload.content.as_str()?.to_owned();
        if text.trim().is_empty() {
            return None;
        }
        return Some(Message {
            role,
            content: text,
            ..Default::default()
        });
    }
    let mut message = Message {
        role,
        ..Default::default()
    };
    let mut content_parts: Vec<ContentPart> = Vec::new();
    for part in parts {
        match part.part_type.as_str() {
            "text" => {
                message.content = join_replay_text(&message.content, &part.text);
            }
            "reasoning" => {
                message.reasoning_content =
                    join_replay_text(&message.reasoning_content, &part.text);
                if !part.signature.trim().is_empty() {
                    message.reasoning_signature = part.signature.trim().to_owned();
                }
            }
            "tool-call" => {
                let arguments = canonical_json_string(&part.args, &part.input, "{}");
                if part.tool_call_id.trim().is_empty() || part.tool_name.trim().is_empty() {
                    continue;
                }
                message.tool_calls.push(ToolCall {
                    id: part.tool_call_id.clone(),
                    call_type: "function".to_owned(),
                    function: ToolFunction {
                        name: part.tool_name.clone(),
                        arguments,
                    },
                    ..Default::default()
                });
            }
            "tool-result" => {
                if message.tool_call_id.trim().is_empty() {
                    message.tool_call_id = part.tool_call_id.clone();
                }
                if message.name.trim().is_empty() {
                    message.name = part.tool_name.clone();
                }
                message.content =
                    join_replay_text(&message.content, &canonical_result_string(&part.result));
            }
            "image" => {
                if let Some(image) = canonical_image_content(&part) {
                    content_parts.push(ContentPart {
                        part_type: "image".to_owned(),
                        text: String::new(),
                        image: Some(image),
                    });
                }
            }
            _ => {}
        }
    }
    message.content_parts = content_parts;
    if message.content.trim().is_empty()
        && message.content_parts.is_empty()
        && message.tool_calls.is_empty()
        && message.tool_call_id.trim().is_empty()
        && message.reasoning_content.trim().is_empty()
        && message.reasoning_signature.trim().is_empty()
    {
        return None;
    }
    Some(message)
}

/// A string-or-compacted-json field, with the fallback when both are
/// empty (Go `canonicalArgumentsString`).
fn canonical_json_string(
    first: &serde_json::Value,
    second: &serde_json::Value,
    empty_default: &str,
) -> String {
    let raw = if first.is_null() { second } else { first };
    canonical_result_string_or(raw, empty_default)
}

fn canonical_result_string(result: &serde_json::Value) -> String {
    canonical_result_string_or(result, "")
}

fn canonical_result_string_or(value: &serde_json::Value, empty_default: &str) -> String {
    if value.is_null() {
        return empty_default.to_owned();
    }
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    let encoded = crate::model::go_json::encode(value);
    if encoded.is_empty() || encoded == "null" {
        return empty_default.to_owned();
    }
    encoded
}

fn canonical_image_content(part: &CanonicalPart) -> Option<ImageContent> {
    if part.image.is_null() {
        return None;
    }
    let data = if let Some(text) = part.image.as_str() {
        text.as_bytes().to_vec()
    } else {
        crate::model::go_json::encode(&part.image).into_bytes()
    };
    Some(ImageContent {
        mime_type: part.mime_type.trim().to_owned(),
        path: String::new(),
        data,
    })
}

/// Go `joinReplayText`.
fn join_replay_text(current: &str, addition: &str) -> String {
    if addition.trim().is_empty() {
        return current.to_owned();
    }
    if current.trim().is_empty() {
        return addition.to_owned();
    }
    format!("{current}\n{addition}")
}

/// Go `decodeReplayBlobItems`: inline replay JSON first, then the blob
/// as replay JSON, then the canonical conversion; failures count as
/// skips. Disk hydration happens first.
pub fn decode_replay_blob_items(
    items: &[Vec<u8>],
    blobs: BlobStore,
    read_disk: &DiskKvReader<'_>,
) -> (Vec<Message>, usize) {
    let blobs = enrich_imported_blobs_from_disk(blobs, items, read_disk);
    let mut messages = Vec::with_capacity(items.len());
    let mut skipped = 0;
    for raw in items {
        if raw.is_empty() {
            continue;
        }
        if let Some(message) = decode_replay_message_json(raw) {
            messages.push(message);
            continue;
        }
        let Some(data) = resolve(&blobs, raw) else {
            skipped += 1;
            continue;
        };
        if let Some(message) = decode_replay_message_json(&data) {
            messages.push(message);
            continue;
        }
        if let Some(message) = convert_canonical_blob_message(&data) {
            messages.push(message);
            continue;
        }
        skipped += 1;
    }
    (messages, skipped)
}

/// Go `restoreImportedReplayUserMessages`: the canonical replay carries
/// no image parts, so they are restored onto the matching user messages
/// by scanning in order.
pub fn restore_imported_replay_user_messages(
    messages: &mut [Message],
    imported_turns: &[Vec<u8>],
    blobs: &BlobStore,
) {
    if messages.is_empty() || imported_turns.is_empty() {
        return;
    }
    let mut cursor = 0usize;
    for raw_turn in imported_turns {
        if raw_turn.is_empty() {
            continue;
        }
        let Ok((Some(turn), _)) = decode_imported_turn(raw_turn, blobs) else {
            continue;
        };
        let Some(agent::conversation_turn_structure::Turn::AgentConversationTurn(agent_turn)) =
            turn.turn.as_ref()
        else {
            continue;
        };
        if agent_turn.user_message.is_empty() {
            continue;
        }
        let Ok(user_message) = decode_imported_user_message(&agent_turn.user_message, blobs) else {
            continue;
        };
        let Some(replay) = crate::prompt::user_message(&user_message) else {
            continue;
        };
        if replay.content_parts.is_empty() {
            continue;
        }
        while cursor < messages.len() {
            if messages[cursor].role.trim() == "user"
                && messages[cursor].content.trim() == replay.content.trim()
            {
                if messages[cursor].content_parts.is_empty() {
                    messages[cursor].content_parts = replay.content_parts.clone();
                }
                if messages[cursor].content.trim().is_empty() {
                    messages[cursor].content = replay.content.clone();
                }
                cursor += 1;
                break;
            }
            cursor += 1;
        }
    }
}
