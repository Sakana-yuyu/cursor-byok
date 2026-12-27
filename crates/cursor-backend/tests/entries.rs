//! The history entries written around a turn's messages, against what Go
//! built.

use cursor_backend::entries::{
    TaskCompletion, background_shell_action_entry, background_subagent_action_entry,
    background_task_completion_entries, mode_alias, mode_change_entry, mode_entry,
    wrap_system_reminder,
};
use cursor_backend::history::HistoryEntry;
use cursor_proto::agent::v1::AgentMode;
use serde_json::{Value, json};

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn row_of(entry: &HistoryEntry) -> Value {
    json!({
        "turn": entry.turn_seq,
        "request": entry.request_id,
        "role": entry.role,
        "kind": entry.kind,
        "payload": entry.payload.as_ref().map(|p| p.get()).unwrap_or(""),
    })
}

#[test]
fn entries_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/entries.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("alias").is_some() {
            let mode = AgentMode::try_from(row["mode"].as_i64().unwrap() as i32).unwrap();
            assert_eq!(mode_alias(mode).unwrap_or(""), text(&row["alias"]), "{row}");
            let entry = mode_entry(
                7,
                " r1 ",
                mode,
                row["explicit"].as_bool().unwrap(),
                text(&row["source"]),
            );
            assert_eq!(entry.is_none(), row["modeErr"], "{row}");
            if let Some(entry) = entry {
                assert_eq!(row_of(&entry), row["modeEntry"], "{row}");
            }
        } else if row.get("change").is_some() {
            let mode = AgentMode::try_from(row["mode"].as_i64().unwrap() as i32).unwrap();
            assert_eq!(
                row_of(&mode_change_entry(3, "r2", mode)),
                row["change"],
                "{row}"
            );
        } else if row.get("shell").is_some() {
            // Go's recorder passed each id with each source; the row says
            // what came out, so read the ids back from it.
            let payload: Value = serde_json::from_str(text(&row["shell"]["payload"])).unwrap();
            let id = text(&payload["value"]["tool_call_id"]);
            let source = text(&payload["value"]["source"]);
            // The trimmed values were written; any padding is lost, so only
            // check the unpadded spellings.
            assert_eq!(
                row_of(&background_shell_action_entry(1, "r", id, source)),
                row["shell"],
                "{row}"
            );
            assert_eq!(
                row_of(&background_subagent_action_entry(1, "r", id, source)),
                row["subagent"],
                "{row}"
            );
        } else {
            let inputs: Vec<Option<TaskCompletion<'_>>> = row["completions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    item.as_object().map(|_| TaskCompletion {
                        task_id: text(&item["task"]),
                        kind: text(&item["kind"]),
                        status: text(&item["status"]),
                        reason: text(&item["reason"]),
                        title: text(&item["title"]),
                        detail: item.get("detail").map(text),
                        output_path: item.get("output").map(text),
                        thread_id: item.get("thread").map(text),
                    })
                })
                .collect();
            let got: Vec<Value> = background_task_completion_entries(5, "r", &inputs)
                .iter()
                .map(row_of)
                .collect();
            assert_eq!(
                Value::Array(got),
                row["entries"].as_array().map_or(json!([]), |e| json!(e)),
                "{row}"
            );
        }
    }
    assert_eq!(rows, 87);
}

#[test]
fn a_reminder_is_wrapped_once() {
    assert_eq!(
        wrap_system_reminder("  x "),
        "<system_reminder>\nx\n</system_reminder>"
    );
    let wrapped = " <system_reminder>\nx\n</system_reminder> ";
    assert_eq!(wrap_system_reminder(wrapped), wrapped.trim());
    assert_eq!(
        wrap_system_reminder("<system_reminder>x"),
        "<system_reminder>\n<system_reminder>x\n</system_reminder>"
    );
    assert_eq!(wrap_system_reminder("  "), "");
}

#[test]
fn action_entries_trim_what_they_name() {
    let entry = background_shell_action_entry(1, " r ", " t1 ", " client ");
    assert_eq!(entry.request_id, "r");
    assert_eq!(
        entry.payload.unwrap().get(),
        r#"{"type":"background_shell_action","value":{"source":"client","tool_call_id":"t1"}}"#
    );
}

#[test]
fn a_prompt_context_note_is_trimmed_and_has_a_user_by_default() {
    use cursor_backend::entries::prompt_context_entry;
    let padded = prompt_context_entry(2, " r ", " s ", "  ", "  hi ");
    let clean = prompt_context_entry(2, "r", "s", "user", "hi");
    assert_eq!(padded.request_id, "r");
    assert_eq!(padded.payload.unwrap().get(), clean.payload.unwrap().get());
}

#[test]
fn the_subagent_entry_has_its_own_type() {
    let entry = background_subagent_action_entry(1, "r", "t", "client");
    assert!(
        entry
            .payload
            .unwrap()
            .get()
            .contains("background_subagent_action")
    );
}
