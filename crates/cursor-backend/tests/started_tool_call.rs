//! Replays recorded tool starts and compares the call shown with Go.

use cursor_backend::started_tool_call::build;
use cursor_proto::agent::v1 as agent;
use prost::Message;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/started_tool_call.jsonl");
    let (mut rows, mut built) = (0, 0);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let got = build(&s(&row["call"]), &s(&row["tool"]), &s(&row["args"]));
        match (got, row["hex"].as_str()) {
            (None, None) => {}
            (Some(got), Some(want)) => {
                built += 1;
                // Map entries are written in any order, so compare what they say.
                let want = agent::ToolCall::decode(unhex(want).as_slice()).unwrap();
                assert_eq!(got, want, "{line}");
            }
            (got, want) => panic!("{line}\n{got:?} vs {want:?}"),
        }
    }
    assert!(rows == 12419 && built > 1000, "{rows} {built}");
}

#[test]
fn todo_merge_presence_matches_go() {
    let text = include_str!("golden/todo_presence.jsonl");
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let got = cursor_backend::todo_args::decode_update_todos(&s(&row["raw"]));
        assert_eq!(got.is_ok(), row["ok"].as_bool().unwrap(), "{line}");
        if let Ok((args, set)) = got {
            assert_eq!(args.merge, row["merge"].as_bool().unwrap(), "{line}");
            assert_eq!(set, row["merge_set"].as_bool().unwrap(), "{line}");
            assert_eq!(args.todos.len() as u64, row["todos"].as_u64().unwrap());
        }
    }
}
