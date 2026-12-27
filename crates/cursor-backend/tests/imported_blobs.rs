//! The imported blob hydration, against the Go decode order and
//! skip-don't-fail rules.

use std::collections::HashMap;

use cursor_backend::imported_blobs::{
    convert_canonical_blob_message, decode_imported_step, decode_imported_turn,
    decode_imported_user_message, decode_replay_blob_items, decode_replay_message_json,
    empty_disk_kv, enrich_imported_blobs_from_disk, imported_blob_turn_messages, imported_turn_ids,
    new_imported_blob_store, resolve, restore_imported_replay_user_messages,
};
use cursor_backend::model::types::Message;
use cursor_proto::agent::v1::conversation_step::Message as StepMessage;
use cursor_proto::agent::v1::conversation_turn_structure::Turn;
use cursor_proto::agent::v1::{
    AgentConversationTurnStructure, AssistantMessage, ConversationStep, ConversationTurnStructure,
    PreFetchedBlob, UserMessage,
};
use prost::Message as _;
use sha2::Digest as _;

fn blob(value: &[u8]) -> PreFetchedBlob {
    PreFetchedBlob {
        id: sha2::Sha256::digest(value).to_vec(),
        value: value.to_vec(),
    }
}

fn turn_proto(user_message: Option<UserMessage>, steps: Vec<ConversationStep>) -> Vec<u8> {
    ConversationTurnStructure {
        turn: Some(Turn::AgentConversationTurn(
            AgentConversationTurnStructure {
                user_message: user_message
                    .map(|message| message.encode_to_vec())
                    .unwrap_or_default(),
                steps: steps.iter().map(|step| step.encode_to_vec()).collect(),
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

fn user_proto(text: &str) -> UserMessage {
    UserMessage {
        text: text.into(),
        ..Default::default()
    }
}

#[test]
fn the_store_validates_prefetched_blobs() {
    // A correct blob passes.
    let store = new_imported_blob_store(&[blob(b"content")]).unwrap();
    assert_eq!(store.len(), 1);
    assert_eq!(
        resolve(&store, &sha2::Sha256::digest(b"content")),
        Some(b"content".to_vec())
    );
    // A wrong id length fails the whole batch.
    let bad = PreFetchedBlob {
        id: b"short".to_vec(),
        value: b"x".to_vec(),
    };
    let error = new_imported_blob_store(&[bad]).unwrap_err();
    assert_eq!(error, "prefetched blob id length 5, want 32");
    // A digest mismatch fails.
    let mut wrong = blob(b"content");
    wrong.id[0] ^= 0xff;
    let error = new_imported_blob_store(&[wrong]).unwrap_err();
    assert!(error.contains("failed SHA-256 validation"));
    // Empty ids skip.
    let skip = PreFetchedBlob {
        id: Vec::new(),
        value: b"x".to_vec(),
    };
    assert!(new_imported_blob_store(&[skip]).unwrap().is_empty());
}

#[test]
fn turns_decode_blob_first_then_inline() {
    let inline = turn_proto(Some(user_proto("hello")), vec![]);
    // Inline turns decode directly.
    let (turn, missing) = decode_imported_turn(&inline, &HashMap::new()).unwrap();
    assert!(turn.is_some());
    assert!(missing.is_none());
    // A reference resolves through the store.
    let store = new_imported_blob_store(&[blob(&inline)]).unwrap();
    let reference = sha2::Sha256::digest(&inline).to_vec();
    let (turn, missing) = decode_imported_turn(&reference, &store).unwrap();
    assert!(turn.is_some());
    assert!(missing.is_none());
    // The same reference without the blob is skipped with its id.
    let (turn, missing) = decode_imported_turn(&reference, &HashMap::new()).unwrap();
    assert!(turn.is_none());
    assert_eq!(missing, Some(reference));
    // Garbage that is neither is an error.
    assert!(decode_imported_turn(b"not a turn at all really!!", &HashMap::new()).is_err());
}

#[test]
fn user_messages_decode_with_the_inline_fallback() {
    let message = user_proto("hello");
    let raw = message.encode_to_vec();
    // Inline decode.
    assert_eq!(
        decode_imported_user_message(&raw, &HashMap::new())
            .unwrap()
            .text,
        "hello"
    );
    // Blob decode.
    let store = new_imported_blob_store(&[blob(&raw)]).unwrap();
    let reference = sha2::Sha256::digest(&raw).to_vec();
    assert_eq!(
        decode_imported_user_message(&reference, &store)
            .unwrap()
            .text,
        "hello"
    );
    // A bare missing reference errors.
    let error = decode_imported_user_message(&reference, &HashMap::new()).unwrap_err();
    assert!(error.contains("missing prefetched user message blob"));
}

#[test]
fn steps_require_a_payload() {
    let step = ConversationStep {
        message: Some(StepMessage::AssistantMessage(AssistantMessage {
            text: "said".into(),
            ..Default::default()
        })),
    };
    let raw = step.encode_to_vec();
    assert!(decode_imported_step(&raw, &HashMap::new()).is_ok());
    // An empty step payload errors.
    let empty = ConversationStep::default().encode_to_vec();
    let error = decode_imported_step(&empty, &HashMap::new()).unwrap_err();
    assert!(error.contains("payload is empty"));
}

#[test]
fn replay_json_needs_a_role_and_content() {
    assert!(decode_replay_message_json(br#"{"role":"user","content":"hi"}"#).is_some());
    assert!(
        decode_replay_message_json(br#"{"content":"hi"}"#).is_none(),
        "no role"
    );
    assert!(
        decode_replay_message_json(br#"{"role":"user"}"#).is_none(),
        "no content"
    );
    assert!(decode_replay_message_json(b"not json").is_none());
    assert!(decode_replay_message_json(b"").is_none());
}

#[test]
fn canonical_messages_convert_part_by_part() {
    // Assistant with reasoning, text and a tool call.
    let raw = br#"{"role":"assistant","content":[
        {"type":"reasoning","text":"thinking","signature":"sig"},
        {"type":"text","text":"answer"},
        {"type":"tool-call","toolCallId":"call-1","toolName":"Read","args":{"path":"x"}}
    ]}"#;
    let message = convert_canonical_blob_message(raw).unwrap();
    assert_eq!(message.role, "assistant");
    assert_eq!(message.reasoning_content, "thinking");
    assert_eq!(message.reasoning_signature, "sig");
    assert_eq!(message.content, "answer");
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].id, "call-1");
    assert_eq!(message.tool_calls[0].function.name, "Read");
    assert_eq!(message.tool_calls[0].function.arguments, r#"{"path":"x"}"#);
    // Tool result.
    let raw = br#"{"role":"tool","content":[
        {"type":"tool-result","toolCallId":"call-1","toolName":"Read","result":"file text"}
    ]}"#;
    let message = convert_canonical_blob_message(raw).unwrap();
    assert_eq!(message.tool_call_id, "call-1");
    assert_eq!(message.name, "Read");
    assert_eq!(message.content, "file text");
    // Plain string content.
    let raw = br#"{"role":"user","content":"plain text"}"#;
    let message = convert_canonical_blob_message(raw).unwrap();
    assert_eq!(message.content, "plain text");
    // A tool-call without id or name is dropped.
    let raw = br#"{"role":"assistant","content":[
        {"type":"tool-call","toolCallId":"","toolName":"Read","args":{}}
    ]}"#;
    assert!(
        convert_canonical_blob_message(raw).is_none(),
        "nothing survives"
    );
}

#[test]
fn blob_items_decode_in_order_and_count_skips() {
    let replay = br#"{"role":"user","content":"inline"}"#.to_vec();
    let canonical =
        br#"{"role":"assistant","content":[{"type":"text","text":"from blob"}]}"#.to_vec();
    let reference = sha2::Sha256::digest(&canonical).to_vec();
    let store = new_imported_blob_store(&[blob(&canonical)]).unwrap();
    let missing = vec![7u8; 32];
    let (messages, skipped) =
        decode_replay_blob_items(&[replay, reference, missing], store, &empty_disk_kv());
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "inline", "inline replay first");
    assert_eq!(
        messages[1].content, "from blob",
        "canonical conversion second"
    );
    assert_eq!(skipped, 1, "the unresolvable reference counts as a skip");
}

#[test]
fn disk_hydration_fills_missing_references() {
    let content = b"blob-content".to_vec();
    let id = sha2::Sha256::digest(&content).to_vec();
    let hex_id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    let reader = move |ids: &[String]| -> Result<HashMap<String, Vec<u8>>, String> {
        assert!(ids.contains(&hex_id), "the missing id is requested");
        let mut values = HashMap::new();
        for id in ids {
            values.insert(id.clone(), b"blob-content".to_vec());
        }
        Ok(values)
    };
    let store = enrich_imported_blobs_from_disk(HashMap::new(), std::slice::from_ref(&id), &reader);
    assert_eq!(resolve(&store, &id), Some(content));
    // Already-resolved refs are not requested again.
    let store = new_imported_blob_store(&[blob(b"x")]).unwrap();
    let x_id = sha2::Sha256::digest(b"x").to_vec();
    let failing = |_ids: &[String]| -> Result<HashMap<String, Vec<u8>>, String> {
        panic!("must not be called for resolved refs");
    };
    let store = enrich_imported_blobs_from_disk(store, &[x_id], &failing);
    assert_eq!(store.len(), 1);
}

#[test]
fn turn_messages_skip_missing_pieces() {
    let message = user_proto("hello there");
    let step = ConversationStep {
        message: Some(StepMessage::AssistantMessage(AssistantMessage {
            text: "answer".into(),
            ..Default::default()
        })),
    };
    let raw_turn = turn_proto(Some(message), vec![step]);
    let (turn, _) = decode_imported_turn(&raw_turn, &HashMap::new()).unwrap();
    let messages = imported_blob_turn_messages(&turn.unwrap(), &HashMap::new()).unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].content.contains("hello there"));
    assert_eq!(messages[1].content, "answer");
}

#[test]
fn turn_ids_collect_only_missing_references() {
    let inline = turn_proto(Some(user_proto("hi")), vec![]);
    let reference = vec![9u8; 32];
    let ids = imported_turn_ids(&[inline, reference.clone()], &HashMap::new()).unwrap();
    assert_eq!(ids, vec![reference]);
}

#[test]
fn user_message_images_restore_onto_matching_messages() {
    // The canonical replay has no image parts; the turn's user message
    // does. They get restored in scan order.
    let mut user = user_proto("look at this");
    user.selected_context = Some(cursor_proto::agent::v1::SelectedContext {
        selected_images: vec![cursor_proto::agent::v1::SelectedImage {
            data_or_blob_id: Some(cursor_proto::agent::v1::selected_image::DataOrBlobId::Data(
                b"png".to_vec(),
            )),
            mime_type: "image/png".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    let raw_turn = turn_proto(Some(user.clone()), vec![]);
    let replayed = cursor_backend::prompt::user_message(&user).unwrap();
    let mut messages = vec![Message {
        role: "user".into(),
        content: replayed.content.clone(),
        ..Default::default()
    }];
    restore_imported_replay_user_messages(&mut messages, &[raw_turn], &HashMap::new());
    assert_eq!(
        messages[0].content_parts.len(),
        replayed.content_parts.len(),
        "the image parts land on the matching user message"
    );
    assert!(!messages[0].content_parts.is_empty());
}
