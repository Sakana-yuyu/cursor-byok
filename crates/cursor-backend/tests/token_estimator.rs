//! `resolveContextPressureTokens` / `conversationHasLocalCarryForwardState`
//! / `estimateContextItemTokens` against the rules Go's token_estimator.go
//! spells out.

use cursor_backend::history::{ConversationFile, HistoryEntry};
use cursor_backend::model::types::Message;
use cursor_backend::token_estimator::*;

fn user(text: &str) -> Message {
    Message {
        role: "user".into(),
        content: text.into(),
        ..Default::default()
    }
}

fn summary_entry(text: &str) -> HistoryEntry {
    HistoryEntry {
        kind: "compaction_summary".into(),
        payload: serde_json::value::RawValue::from_string(
            serde_json::json!({"summary": text}).to_string(),
        )
        .ok(),
        ..Default::default()
    }
}

#[test]
fn pressure_without_a_conversation_is_the_plain_estimate() {
    let messages = vec![user("hello world")];
    let plain = resolve_context_pressure_tokens(None, &messages, &[]);
    let with_empty =
        resolve_context_pressure_tokens(Some(&ConversationFile::default()), &messages, &[]);
    assert_eq!(plain, with_empty);
    assert!(plain > 0, "the heuristic counts the message");
}

#[test]
fn pressure_takes_the_persisted_usage_when_it_is_larger() {
    // Go: maxPositive(tokens, conversation.TokenDetailsUsedTokens) — the
    // provider-reported figure floors the estimate because the heuristic
    // undercounts large histories.
    let messages = vec![user("hi")];
    let small = resolve_context_pressure_tokens(None, &messages, &[]);
    let conversation = ConversationFile {
        token_details_used_tokens: 100_000,
        ..Default::default()
    };
    assert_eq!(
        resolve_context_pressure_tokens(Some(&conversation), &messages, &[]),
        100_000
    );
    let _ = small;
}

#[test]
fn pressure_floors_to_the_pending_compaction_marker() {
    let messages = vec![user("hi")];
    let conversation = ConversationFile {
        auto_compaction_pending: true,
        auto_compaction_prompt_tokens: 42_000,
        ..Default::default()
    };
    assert_eq!(
        resolve_context_pressure_tokens(Some(&conversation), &messages, &[]),
        42_000
    );
    // Not pending — the marker is not read.
    let settled = ConversationFile {
        auto_compaction_pending: false,
        auto_compaction_prompt_tokens: 42_000,
        ..Default::default()
    };
    assert_ne!(
        resolve_context_pressure_tokens(Some(&settled), &messages, &[]),
        42_000
    );
}

#[test]
fn pressure_uses_the_anchor_when_it_applies() {
    // The measured request held two messages; only the delta past them is
    // estimated, so the total grows with the anchor instead of the whole
    // history's heuristic.
    let messages = vec![user("first"), user("second"), user("third")];
    let conversation = ConversationFile {
        usage_anchor_tokens: 9_000,
        usage_anchor_message_count: 2,
        ..Default::default()
    };
    let tokens = resolve_context_pressure_tokens(Some(&conversation), &messages, &[]);
    let delta_only = tokens - 9_000;
    assert!(delta_only > 0, "the third message is estimated on top");
    let full = resolve_context_pressure_tokens(None, &messages, &[]);
    assert!(
        delta_only < full,
        "the delta past the anchor is smaller than the whole estimate"
    );
    // History rewritten shorter than the anchor — it lapses.
    let rewritten = vec![user("only")];
    let tokens = resolve_context_pressure_tokens(Some(&conversation), &rewritten, &[]);
    assert_eq!(
        tokens,
        resolve_context_pressure_tokens(None, &rewritten, &[]),
        "the lapsed anchor falls back to the plain estimate"
    );
}

#[test]
fn carry_forward_state_needs_a_summary_entry() {
    assert!(!has_local_carry_forward_state(None));
    assert!(!has_local_carry_forward_state(Some(
        &ConversationFile::default()
    )));
    let conversation = ConversationFile {
        entries: vec![summary_entry("the work so far")],
        ..Default::default()
    };
    assert!(has_local_carry_forward_state(Some(&conversation)));
    // A blank summary does not count.
    let blank = ConversationFile {
        entries: vec![summary_entry("   ")],
        ..Default::default()
    };
    assert!(!has_local_carry_forward_state(Some(&blank)));
}

#[test]
fn context_item_tokens_count_the_protojson_body() {
    let item = cursor_proto::aiserver::v1::ContextItem::default();
    let tokens = estimate_context_item_tokens(&item);
    // An empty item marshals to `{}` — trimmed non-empty, two runes, one token.
    assert_eq!(tokens, 1);
}
