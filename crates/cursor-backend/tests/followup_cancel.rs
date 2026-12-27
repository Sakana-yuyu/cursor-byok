//! Replays recorded follow-up cancel logic and compares it with Go.

use cursor_backend::followup_cancel::*;
use cursor_backend::history::HistoryEntry;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[derive(serde::Deserialize)]
struct Line {
    #[serde(default)]
    entries: Option<Vec<HistoryEntry>>,
}

#[test]
fn matches_go() {
    let (mut rows, mut produced) = (0, 0);
    for line in include_str!("golden/followup_cancel.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "reason" => assert_eq!(
                is_follow_up_cancel_reason(&s(&row["in"])),
                row["out"].as_bool().unwrap(),
                "{line}"
            ),
            "exec_kind" => assert_eq!(
                is_delegation_exec_kind(&s(&row["in"])),
                row["out"].as_bool().unwrap(),
                "{line}"
            ),
            "state" => assert_eq!(
                is_backgrounded_pending_exec(&s(&row["in"])),
                row["out"].as_bool().unwrap(),
                "{line}"
            ),
            "args" => {
                assert_eq!(
                    description_from_args(&s(&row["in"])),
                    s(&row["desc"]),
                    "{line}"
                );
                assert_eq!(
                    task_tool_result_payload(&s(&row["in"])),
                    s(&row["payload"]),
                    "{line}"
                );
            }
            "text" => {
                let values: Value = serde_json::from_str(&s(&row["in"])).unwrap();
                assert_eq!(
                    replay_text(values.as_object().unwrap()),
                    s(&row["out"]),
                    "{line}"
                );
            }
            "aggregate" => {
                let tasks: Vec<Value> = row["tasks"].as_array().cloned().unwrap_or_default();
                let owned: Vec<[String; 6]> = tasks
                    .iter()
                    .map(|t| {
                        [
                            s(&t["model_id"]),
                            s(&t["group"]),
                            s(&t["task"]),
                            s(&t["status"]),
                            s(&t["output"]),
                            s(&t["error"]),
                        ]
                    })
                    .collect();
                let tasks: Vec<Task> = owned
                    .iter()
                    .map(|t| Task {
                        model_id: &t[0],
                        model_group_id: &t[1],
                        task_id: &t[2],
                        status: &t[3],
                        output: &t[4],
                        error: &t[5],
                    })
                    .collect();
                assert_eq!(
                    aggregate_replay_text(&tasks, &s(&row["raw"])),
                    s(&row["out"]),
                    "{line}"
                );
            }
            _ => {
                let entries = serde_json::from_str::<Line>(line)
                    .unwrap()
                    .entries
                    .unwrap_or_default();
                let got = pending_entries(&entries, &s(&row["req"]), row["turn"].as_i64().unwrap());
                let want = row["out"].as_array().cloned().unwrap_or_default();
                assert_eq!(got.len(), want.len(), "{line}");
                for (got, want) in got.iter().zip(&want) {
                    assert_eq!(got.turn_seq, want["turn_seq"].as_i64().unwrap(), "{line}");
                    assert_eq!(got.request_id, s(&want["request_id"]), "{line}");
                    assert_eq!(got.role, s(&want["role"]), "{line}");
                    assert_eq!(got.kind, s(&want["kind"]), "{line}");
                    assert_eq!(got.payload.as_deref().unwrap().get(), s(&want["payload"]));
                    produced += 1;
                }
                let hashes = row["hashes"].as_array().cloned().unwrap_or_default();
                assert_eq!(hashes.len(), entries.len(), "{line}");
                for (entry, want) in entries.iter().zip(&hashes) {
                    assert_eq!(
                        replayed_content_hash(entry).as_deref(),
                        want.as_str(),
                        "{line}"
                    );
                }
            }
        }
    }
    assert_eq!(rows, 1739);
    assert!(produced > 100);
}
