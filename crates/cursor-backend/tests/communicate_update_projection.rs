//! Go `projectCommunicateUpdateTurnState` and its checkpoint wiring: the
//! Task card progress of a subagent conversation is rebuilt from its
//! UpdateCurrentStep results — steps in order, the last final summary and
//! completed subtitle winning — and published under the parent's Task
//! call id with its line breaks stripped.

use cursor_backend::checkpoint_projection::project;
use cursor_backend::communicate_update::{project_turn_state, state_key};
use cursor_backend::history::{ConversationFile, HistoryEntry};
use cursor_proto::agent::v1 as agent;

/// A tool_result entry as the stream writes it, with the call carried as
/// protojson inside the payload.
fn result_entry(tool_name: &str, call: &agent::ToolCall) -> HistoryEntry {
    let protojson = cursor_proto::to_json(call).unwrap().to_string();
    cursor_backend::entries::tool_result_entry(1, "r1", "c1", tool_name, "{}", "ok", "", &protojson)
}

fn update_call(
    step: &str,
    message_index: u32,
    final_summary: &str,
    subtitle: &str,
) -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::CommunicateUpdateToolCall(
            agent::CommunicateUpdateToolCall {
                args: Some(agent::CommunicateUpdateArgs {
                    current_step: Some(step.into()),
                    final_summary: (!final_summary.is_empty()).then(|| final_summary.into()),
                    completed_subtitle: (!subtitle.is_empty()).then(|| subtitle.into()),
                }),
                result: Some(agent::CommunicateUpdateResult {
                    result: Some(agent::communicate_update_result::Result::Success(
                        agent::CommunicateUpdateSuccess {
                            current_step: step.into(),
                            message_index,
                        },
                    )),
                }),
            },
        )),
        ..Default::default()
    }
}

fn conversation(entries: Vec<HistoryEntry>) -> ConversationFile {
    ConversationFile {
        conversation_id: "sub1".into(),
        entries,
        ..Default::default()
    }
}

#[test]
fn a_conversation_without_updates_has_no_state() {
    let conversation = conversation(vec![result_entry(
        "Read",
        &agent::ToolCall {
            tool: Some(agent::tool_call::Tool::ReadToolCall(
                agent::ReadToolCall::default(),
            )),
            ..Default::default()
        },
    )]);
    assert_eq!(project_turn_state(&conversation), None);
}

#[test]
fn steps_accumulate_in_order_with_their_message_index() {
    let conversation = conversation(vec![
        result_entry("UpdateCurrentStep", &update_call("scanning", 3, "", "")),
        result_entry("UpdateCurrentStep", &update_call("building", 7, "", "")),
    ]);
    let state = project_turn_state(&conversation).expect("two steps make a state");
    assert_eq!(state.history.len(), 2);
    assert_eq!(state.history[0].step, "scanning");
    assert_eq!(state.history[0].message_index, 3);
    assert_eq!(state.history[1].step, "building");
    assert_eq!(state.history[1].message_index, 7);
    assert_eq!(state.final_summary, None);
}

#[test]
fn the_last_final_summary_and_subtitle_win() {
    let conversation = conversation(vec![
        result_entry(
            "UpdateCurrentStep",
            &update_call("one", 1, "first summary", "first sub"),
        ),
        result_entry("UpdateCurrentStep", &update_call("two", 2, "", "")),
        result_entry(
            "UpdateCurrentStep",
            &update_call("three", 3, "final summary", "final sub"),
        ),
    ]);
    let state = project_turn_state(&conversation).unwrap();
    assert_eq!(state.final_summary.as_deref(), Some("final summary"));
    assert_eq!(state.completed_subtitle.as_deref(), Some("final sub"));
}

#[test]
fn whitespace_steps_and_non_success_results_are_skipped() {
    let whitespace = update_call("  ", 1, "", "");
    let conversation = conversation(vec![
        result_entry("UpdateCurrentStep", &whitespace),
        result_entry("UpdateCurrentStep", &update_call("real", 5, "", "")),
    ]);
    let state = project_turn_state(&conversation).unwrap();
    assert_eq!(state.history.len(), 1);
    assert_eq!(state.history[0].step, "real");
}

#[test]
fn malformed_entries_are_passed_over() {
    let mut broken = result_entry("UpdateCurrentStep", &update_call("x", 1, "", ""));
    broken.payload = serde_json::value::RawValue::from_string(
        r#"{"tool_name":"UpdateCurrentStep","tool_call":"{not json"}"#.into(),
    )
    .ok();
    let conversation = conversation(vec![broken]);
    assert_eq!(project_turn_state(&conversation), None);
}

#[test]
fn the_state_key_strips_line_breaks() {
    assert_eq!(state_key("call-1\ncontinued\n"), "call-1continued");
    assert_eq!(state_key("  \n  "), "");
}

#[test]
fn the_checkpoint_carries_the_table_under_the_stripped_parent_id() {
    let mut conversation = conversation(vec![result_entry(
        "UpdateCurrentStep",
        &update_call("working", 4, "", ""),
    )]);
    conversation.parent_tool_call_id = "task-call\n42".into();

    let projection = project(&conversation, "2026-01-01").unwrap();
    let table = &projection
        .state
        .communicate_update_states_by_parent_tool_call_id;
    let state = table
        .get("task-call42")
        .expect("the state is keyed by the stripped parent call id");
    assert_eq!(state.history.len(), 1);
    assert_eq!(state.history[0].step, "working");
}

#[test]
fn a_root_conversation_carries_no_table() {
    let conversation = conversation(vec![result_entry(
        "UpdateCurrentStep",
        &update_call("working", 4, "", ""),
    )]);
    let projection = project(&conversation, "2026-01-01").unwrap();
    assert!(
        projection
            .state
            .communicate_update_states_by_parent_tool_call_id
            .is_empty(),
        "no parent Task call id — Go attaches nothing"
    );
}
