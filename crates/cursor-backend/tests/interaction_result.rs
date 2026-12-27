//! What is done with a user's answer, against Go's watchdog payload and tool
//! lists, and the rest written out from `handleInteractionResult`.

use std::time::Duration;

use cursor_backend::exec_result::Record;
use cursor_backend::interaction_result::{
    INTERACTION_TIMEOUT, is_immediate_native_tool, is_local_state_tool, missing_error, plan,
    timeout_payload,
};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[test]
fn watchdog_payloads_and_tool_lists_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/interaction.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("payload").is_some() {
            let got = timeout_payload(text(&row["id"]), text(&row["kind"]), text(&row["reason"]));
            assert_eq!(got, text(&row["payload"]), "{row}");
        } else {
            let name = text(&row["tool"]);
            assert_eq!(is_immediate_native_tool(name), row["immediate"], "{row}");
            assert_eq!(is_local_state_tool(name), row["local"], "{row}");
        }
    }
    assert_eq!(rows, 63);
}

#[test]
fn the_user_has_fifteen_minutes() {
    assert_eq!(INTERACTION_TIMEOUT, Duration::from_secs(900));
}

#[test]
fn an_answer_for_no_question_is_an_error_unless_it_was_just_answered() {
    assert_eq!(missing_error(false), Some("pending interaction not found"));
    assert_eq!(missing_error(true), None);
}

#[test]
fn an_answer_is_recorded_and_a_plan_ends_the_turn() {
    let planned = plan("ask_question", true, "rc", "pc", "");
    assert_eq!(planned.record, Record::Call { tool_call_id: "rc" });
    assert!(!planned.complete_after && planned.has_tool_call);
    let planned = plan("create_plan", false, "rc", "pc", " text ");
    assert_eq!(planned.record, Record::Payload { tool_call_id: "pc" });
    assert!(planned.complete_after && !planned.has_tool_call);
    assert_eq!(
        plan(" create_plan ", false, "", "", "").record,
        Record::Nothing
    );
    assert!(plan(" create_plan ", false, "", "", "").complete_after);
}

#[test]
fn both_todo_tools_keep_local_state() {
    assert!(is_local_state_tool("ReadTodos") && is_local_state_tool(" TodoWrite "));
    assert!(!is_local_state_tool("Todo"));
}
