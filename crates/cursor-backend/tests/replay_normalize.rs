//! The replay normalization chain, scenario by scenario against Go.

use cursor_backend::model::types::{Message, ToolCall, ToolFunction};
use cursor_backend::replay_normalize::{
    TODO_SECTION_REMINDER_MESSAGE, coalesce_interleaved_replay_tool_batches,
    filter_checkpoint_persistent_tool_replay, filter_internal_prompt_context_replay,
    filter_legacy_plain_write_replay, filter_provider_suppressed_tool_replay_messages,
    is_internal_prompt_context_content, is_legacy_plain_write_tool_call, merge_replay_reasoning,
    normalize_replay_message_sequence, replay_tool_call_group_id,
    trim_replay_dangling_assistant_tool_calls,
};

fn assistant(content: &str, calls: &[(&str, &str, &str)]) -> Message {
    Message {
        role: "assistant".into(),
        content: content.into(),
        tool_calls: calls
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: id.to_string(),
                call_type: "function".into(),
                function: ToolFunction {
                    name: name.to_string(),
                    arguments: args.to_string(),
                },
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn tool_result(id: &str, name: &str, content: &str) -> Message {
    Message {
        role: "tool".into(),
        tool_call_id: id.into(),
        name: name.into(),
        content: content.into(),
        ..Default::default()
    }
}

fn user(content: &str) -> Message {
    Message {
        role: "user".into(),
        content: content.into(),
        ..Default::default()
    }
}

fn roles_and_ids(messages: &[Message]) -> Vec<(String, Vec<String>)> {
    messages
        .iter()
        .map(|message| {
            (
                message.role.clone(),
                if message.role == "assistant" {
                    message
                        .tool_calls
                        .iter()
                        .map(|call| call.id.clone())
                        .collect()
                } else {
                    vec![message.tool_call_id.clone()]
                },
            )
        })
        .collect()
}

#[test]
fn reasoning_merge_collapses_and_joins() {
    assert_eq!(merge_replay_reasoning("", "right"), "right");
    assert_eq!(merge_replay_reasoning("left", ""), "left");
    assert_eq!(merge_replay_reasoning("same", "same"), "same");
    assert_eq!(merge_replay_reasoning("left", "right"), "left\n\nright");
}

#[test]
fn tool_call_group_ids_read_the_two_namespaces() {
    assert_eq!(replay_tool_call_group_id("batch::call-1"), "batch");
    assert_eq!(replay_tool_call_group_id("tc_abc123_call"), "tc_abc123");
    assert_eq!(replay_tool_call_group_id("plain-id"), "");
    assert_eq!(replay_tool_call_group_id(""), "");
}

#[test]
fn continuation_assistant_messages_merge() {
    // Two assistant fragments in a row, both pure tool calls: one message.
    let merged = normalize_replay_message_sequence(&[
        assistant("", &[("call-1", "Read", "{}")]),
        assistant("", &[("call-2", "Write", "{}")]),
        tool_result("call-1", "Read", "one"),
        tool_result("call-2", "Write", "two"),
    ]);
    let shape = roles_and_ids(&merged);
    assert_eq!(
        shape,
        vec![
            (
                "assistant".to_owned(),
                vec!["call-1".to_owned(), "call-2".to_owned()]
            ),
            ("tool".to_owned(), vec!["call-1".to_owned()]),
            ("tool".to_owned(), vec!["call-2".to_owned()]),
        ],
        "the continuation merges and re-indexes"
    );
    assert_eq!(merged[0].tool_calls[0].index, 0);
    assert_eq!(merged[0].tool_calls[1].index, 1);
}

#[test]
fn assistant_text_breaks_the_merge() {
    // Content in the continuation blocks the merge — test the merge
    // primitive directly since dangling calls would trim away otherwise.
    let mut messages = vec![assistant("", &[("call-1", "Read", "{}")])];
    let continuation = assistant("some text", &[("call-2", "Write", "{}")]);
    assert!(
        !cursor_backend::replay_normalize::merge_replay_assistant_tool_calls(
            &mut messages,
            &continuation
        ),
        "content in the second blocks merging"
    );
    assert_eq!(messages[0].tool_calls.len(), 1);
    // And a bare continuation does merge.
    let bare = assistant("", &[("call-2", "Write", "{}")]);
    assert!(
        cursor_backend::replay_normalize::merge_replay_assistant_tool_calls(&mut messages, &bare)
    );
    assert_eq!(messages[0].tool_calls.len(), 2);
}

#[test]
fn dangling_calls_trim_away_and_orphaned_results_follow() {
    // call-1 gets its result, call-2 never does.
    let trimmed = trim_replay_dangling_assistant_tool_calls(&[
        assistant("", &[("call-1", "Read", "{}"), ("call-2", "Write", "{}")]),
        tool_result("call-1", "Read", "one"),
    ]);
    let shape = roles_and_ids(&trimmed);
    assert_eq!(
        shape,
        vec![
            ("assistant".to_owned(), vec!["call-1".to_owned()]),
            ("tool".to_owned(), vec!["call-1".to_owned()]),
        ],
        "the unanswered call and the orphaned result both leave"
    );
    // A message whose calls all dangle survives only when it has content.
    let trimmed = trim_replay_dangling_assistant_tool_calls(&[assistant(
        "final words",
        &[("call-1", "Read", "{}")],
    )]);
    assert_eq!(trimmed.len(), 1);
    assert!(trimmed[0].tool_calls.is_empty());
    assert_eq!(trimmed[0].content, "final words");
    // Empty content and no reasoning: the message disappears entirely.
    let trimmed =
        trim_replay_dangling_assistant_tool_calls(&[assistant("", &[("call-1", "Read", "{}")])]);
    assert!(trimmed.is_empty());
}

#[test]
fn interleaved_batches_coalesce_back() {
    // Provider streamed: call batch, one result, more calls, plain text,
    // another result.
    let coalesced = coalesce_interleaved_replay_tool_batches(&[
        assistant("", &[("batch::1", "Read", "{}")]),
        tool_result("batch::1", "Read", "one"),
        assistant("", &[("batch::2", "Write", "{}")]),
        tool_result("batch::2", "Write", "two"),
    ]);
    let shape = roles_and_ids(&coalesced);
    assert_eq!(
        shape,
        vec![
            (
                "assistant".to_owned(),
                vec!["batch::1".to_owned(), "batch::2".to_owned()]
            ),
            ("tool".to_owned(), vec!["batch::1".to_owned()]),
            ("tool".to_owned(), vec!["batch::2".to_owned()]),
        ],
        "same-batch continuations merge into one batch"
    );
}

#[test]
fn deferred_text_lands_after_the_results() {
    let coalesced = coalesce_interleaved_replay_tool_batches(&[
        assistant("", &[("batch::1", "Read", "{}")]),
        Message {
            role: "assistant".into(),
            content: "thinking out loud".into(),
            ..Default::default()
        },
        tool_result("batch::1", "Read", "one"),
    ]);
    let shape: Vec<&str> = coalesced.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        shape,
        vec!["assistant", "tool", "assistant"],
        "plain text defers behind the results"
    );
    assert_eq!(coalesced[2].content, "thinking out loud");
}

#[test]
fn different_batches_do_not_coalesce() {
    let coalesced = coalesce_interleaved_replay_tool_batches(&[
        assistant("", &[("alpha::1", "Read", "{}")]),
        assistant("", &[("beta::1", "Read", "{}")]),
    ]);
    assert_eq!(coalesced.len(), 2, "different groups stay apart");
}

#[test]
fn provider_suppressed_calls_leave_with_their_results() {
    let filtered = filter_provider_suppressed_tool_replay_messages(&[
        assistant(
            "",
            &[("call-1", "GenerateImage", "{}"), ("call-2", "Read", "{}")],
        ),
        tool_result("call-1", "GenerateImage", "image"),
        tool_result("call-2", "Read", "content"),
    ]);
    let shape = roles_and_ids(&filtered);
    assert_eq!(
        shape,
        vec![
            ("assistant".to_owned(), vec!["call-2".to_owned()]),
            ("tool".to_owned(), vec!["call-2".to_owned()]),
        ],
        "GenerateImage is suppressed for providers"
    );
    // A tool result naming the suppressed tool leaves even without a
    // matching skipped id.
    let filtered = filter_provider_suppressed_tool_replay_messages(&[tool_result(
        "x",
        "GenerateImage",
        "image",
    )]);
    assert!(filtered.is_empty());
}

#[test]
fn legacy_plain_write_calls_leave() {
    assert!(is_legacy_plain_write_tool_call("Write", ""));
    assert!(is_legacy_plain_write_tool_call("Write", "{}"));
    assert!(is_legacy_plain_write_tool_call("Write", "null"));
    assert!(!is_legacy_plain_write_tool_call(
        "Write",
        "{\"path\":\"x\"}"
    ));
    assert!(!is_legacy_plain_write_tool_call("Read", "{}"));
    let filtered = filter_legacy_plain_write_replay(&[
        assistant("", &[("call-1", "Write", "{}")]),
        tool_result("call-1", "Write", "done"),
        user("hello"),
    ]);
    let shape = roles_and_ids(&filtered);
    assert_eq!(shape, vec![("user".to_owned(), vec!["".to_owned()])]);
}

#[test]
fn internal_prompt_context_messages_leave() {
    assert!(is_internal_prompt_context_content(
        TODO_SECTION_REMINDER_MESSAGE
    ));
    assert!(is_internal_prompt_context_content(
        "<system_reminder>You recently successfully edited x; the latest source of truth is the most recent successful edit</system_reminder>"
    ));
    assert!(!is_internal_prompt_context_content("ordinary user text"));
    let filtered = filter_internal_prompt_context_replay(&[
        user(TODO_SECTION_REMINDER_MESSAGE),
        user("keep me"),
    ]);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].content, "keep me");
}

#[test]
fn checkpoint_replay_keeps_only_edit_tools() {
    let filtered = filter_checkpoint_persistent_tool_replay(&[
        assistant("", &[("call-1", "Read", "{}"), ("call-2", "Edit", "{}")]),
        tool_result("call-1", "Read", "one"),
        tool_result("call-2", "Edit", "two"),
    ]);
    let shape = roles_and_ids(&filtered);
    assert_eq!(
        shape,
        vec![
            ("assistant".to_owned(), vec!["call-2".to_owned()]),
            ("tool".to_owned(), vec!["call-2".to_owned()]),
        ],
        "Read leaves, Edit stays"
    );
}

#[test]
fn reasoning_signature_merge_keeps_matching_and_drops_conflicting() {
    // Fragments of one batch separated by results coalesce back into one
    // message; matching signatures and content merge.
    let mut first = assistant("", &[("batch::1", "Read", "{}")]);
    first.reasoning_content = "thinking".into();
    first.reasoning_signature = "sig".into();
    first.reasoning_signature_source = "anthropic".into();
    let mut second = assistant("", &[("batch::2", "Write", "{}")]);
    second.reasoning_content = "more".into();
    second.reasoning_signature = "sig".into();
    second.reasoning_signature_source = "anthropic".into();
    let merged = normalize_replay_message_sequence(&[
        first,
        tool_result("batch::1", "Read", "one"),
        second,
        tool_result("batch::2", "Write", "two"),
    ]);
    assert_eq!(merged[0].reasoning_content, "thinking\n\nmore");
    assert_eq!(merged[0].reasoning_signature, "sig");
    // Conflicting signatures void each other.
    let mut first = assistant("", &[("batch::1", "Read", "{}")]);
    first.reasoning_signature = "sig-a".into();
    let mut second = assistant("", &[("batch::2", "Write", "{}")]);
    second.reasoning_signature = "sig-b".into();
    let merged = normalize_replay_message_sequence(&[
        first,
        tool_result("batch::1", "Read", "one"),
        second,
        tool_result("batch::2", "Write", "two"),
    ]);
    assert_eq!(
        merged[0].reasoning_signature, "",
        "conflicting signatures cancel"
    );
    assert_eq!(merged[0].reasoning_signature_source, "");
}

#[test]
fn the_full_chain_orders_like_go() {
    // Suppression happens before coalescing, coalescing before trimming:
    // an interleaved batch with a suppressed call inside ends as one
    // assistant message with the surviving call and its result.
    let sequence = normalize_replay_message_sequence(&[
        assistant("", &[("batch::1", "GenerateImage", "{}")]),
        tool_result("batch::1", "GenerateImage", "image"),
        assistant("", &[("batch::2", "Read", "{}")]),
        tool_result("batch::2", "Read", "content"),
    ]);
    let shape = roles_and_ids(&sequence);
    assert_eq!(
        shape,
        vec![
            ("assistant".to_owned(), vec!["batch::2".to_owned()]),
            ("tool".to_owned(), vec!["batch::2".to_owned()]),
        ]
    );
}
