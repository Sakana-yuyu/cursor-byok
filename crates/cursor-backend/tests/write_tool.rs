//! Replays recorded Write-tool logic and compares it with Go.

use cursor_backend::write_tool::*;
use cursor_proto::agent::v1::EditResult;
use prost::Message;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn bytes(value: &Value) -> Vec<u8> {
    hex::decode(s(value)).unwrap()
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/write_tool.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "decode" => match (decode_args(&s(&row["raw"])), row.get("err")) {
                (Ok(args), None) => {
                    assert_eq!(args.path, s(&row["path"]), "{line}");
                    assert_eq!(args.contents, s(&row["contents"]), "{line}");
                    assert_eq!(args_json(&args), s(&row["json"]), "{line}");
                }
                (Err(got), Some(want)) => {
                    let want = s(want);
                    // Syntax errors read differently in serde: compare the start only.
                    if want.ends_with("unexpected end of JSON input") {
                        assert!(got.starts_with("decode write args failed: "), "{line}");
                    } else {
                        assert_eq!(got, want, "{line}");
                    }
                }
                other => panic!("{line}: {other:?}"),
            },
            "success" => {
                let (path, before, after) = (s(&row["path"]), s(&row["before"]), s(&row["after"]));
                let result = build_successful_result(&path, &before, &after);
                assert_eq!(result.encode_to_vec(), bytes(&row["out"]), "{line}");
                let call = build_completed_tool_call(&path, &after, Some(result));
                assert_eq!(call.encode_to_vec(), bytes(&row["call"]), "{line}");
                let (diff, _, _) = cursor_backend::edit_diff::compute_edit_diff(&before, &after);
                assert_eq!(bounded_diff_string(&diff), s(&row["bounded"]), "{line}");
            }
            _ => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| EditResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                let path = s(&row["path"]);
                let input = input.as_ref();
                assert_eq!(summarize_history_result(&path, input), s(&row["summary"]));
                assert_eq!(result_path(input), s(&row["result_path"]), "{line}");
                assert_eq!(
                    build_started_history_tool_call(&path).encode_to_vec(),
                    bytes(&row["started"]),
                    "{line}"
                );
                assert_eq!(
                    build_completed_history_tool_call(&path, input).encode_to_vec(),
                    bytes(&row["hist"]),
                    "{line}"
                );
                match (compact_history_result(&path, input), &row["compact"]) {
                    (None, Value::Null) => {}
                    (Some(got), want) => assert_eq!(got.encode_to_vec(), bytes(want), "{line}"),
                    (None, _) => panic!("{line}"),
                }
            }
        }
    }
    assert_eq!(rows, 69);
}
