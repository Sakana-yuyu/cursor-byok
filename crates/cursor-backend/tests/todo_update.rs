//! What a TodoWrite call leads to, against what Go decided.

use cursor_backend::todo_update::{Outcome, decide, missing_active_ids, unsafe_replace_error};
use cursor_proto::agent::v1::TodoItem;
use serde_json::Value;

fn items(value: &Value) -> Vec<TodoItem> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|i| TodoItem {
            id: i["id"].as_str().unwrap().into(),
            content: i["content"].as_str().unwrap().into(),
            status: i["status"].as_i64().unwrap() as i32,
            created_at: i["created"].as_i64().unwrap(),
            updated_at: i["updated"].as_i64().unwrap(),
            dependencies: i["deps"]
                .as_array()
                .map(|d| d.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
                .unwrap_or_default(),
        })
        .collect()
}

#[test]
fn todo_updates_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/todo_update.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let outcome = decide(
            &items(&row["existing"]),
            &items(&row["todos"]),
            row["merge"].as_bool().unwrap(),
            row["merge_set"].as_bool().unwrap(),
            5000,
        );
        match (&outcome, row.get("error")) {
            (Outcome::Error(got), Some(want)) => assert_eq!(got, want.as_str().unwrap(), "{row}"),
            (Outcome::Success { todos, merged }, None) => {
                assert_eq!(*merged, row["merged"].as_bool().unwrap(), "{row}");
                assert_eq!(todos, &items(&row["success"]), "{row}");
            }
            _ => panic!("{outcome:?} vs {row}"),
        }
    }
    assert_eq!(rows, 476);
}

#[test]
fn the_unsafe_replace_message_names_what_is_missing() {
    assert!(unsafe_replace_error(&[]).ends_with("include every active todo"));
    assert!(
        unsafe_replace_error(&["a".into(), "b".into()])
            .ends_with("; missing active todo ids: a, b")
    );
    assert!(missing_active_ids(&[], &[]).is_empty());
}
