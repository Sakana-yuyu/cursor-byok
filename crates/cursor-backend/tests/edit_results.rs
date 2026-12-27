//! Replays recorded edit results and compares them with Go, byte for byte.

use cursor_backend::edit_results::*;
use cursor_proto::agent::v1::{EditResult, ExecClientControlMessage, ReadResult, WriteResult};
use prost::Message;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn bytes(value: &Value) -> Vec<u8> {
    hex::decode(s(value)).unwrap()
}

fn encoded(message: &impl Message) -> Vec<u8> {
    message.encode_to_vec()
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/edit_results.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let path = s(&row["path"]);
        match s(&row["kind"]).as_str() {
            "eol" => {
                let content = s(&row["content"]);
                let fallback = s(&row["fallback"]);
                assert_eq!(
                    dominant_line_ending(&content, &fallback),
                    s(&row["dom"]),
                    "{line}"
                );
                let n = normalize_edit_content_line_endings(&content);
                assert_eq!(n.text, s(&row["text"]), "{line}");
                let offsets: Vec<usize> = row["offsets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_u64().unwrap() as usize)
                    .collect();
                assert_eq!(n.original_offsets, offsets, "{line}");
                assert_eq!(
                    normalize_line_endings_to_lf(&content),
                    s(&row["lf"]),
                    "{line}"
                );
                assert_eq!(
                    normalize_replacement_line_endings(&content, &s(&row["le"])),
                    s(&row["repl"]),
                    "{line}"
                );
                assert_eq!(
                    count_changed_lines(&content) as i64,
                    row["count"].as_i64().unwrap()
                );
            }
            "build" => {
                let msg = s(&row["msg"]);
                let error = build_edit_error_result(&path, &msg);
                assert_eq!(encoded(&error), bytes(&row["err"]), "{line}");
                let (before, after) = (s(&row["before"]), s(&row["after"]));
                let (diff, note) = (s(&row["diff"]), s(&row["note"]));
                let (added, removed) = (
                    row["added"].as_i64().unwrap() as i32,
                    row["removed"].as_i64().unwrap() as i32,
                );
                let ok = build_successful_edit_result(
                    &path, &before, &after, &diff, added, removed, &note,
                );
                assert_eq!(encoded(&ok), bytes(&row["ok"]), "{line}");
                let payload = EditPayload {
                    before_content: before,
                    after_content: after,
                    diff_string: diff,
                    lines_added: added,
                    lines_removed: removed,
                    message: note,
                };
                let fin = build_final_edit_success_result(&path, &s(&row["final_after"]), &payload);
                assert_eq!(encoded(&fin), bytes(&row["fin"]), "{line}");
                assert_eq!(
                    encoded(&build_completed_edit_tool_call(&path, error)),
                    bytes(&row["call"])
                );
            }
            "read" => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| ReadResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                let out = build_edit_result_from_read_result(&path, input.as_ref());
                assert_eq!(encoded(&out), bytes(&row["out"]), "{line}");
                if let (Some(input), Some(want)) = (&input, row.get("extract")) {
                    let got = extract_read_content_for_edit(input);
                    assert_eq!(got.is_some(), want[1].as_bool().unwrap(), "{line}");
                    if let Some(text) = got {
                        assert_eq!(text, s(&want[0]), "{line}");
                    }
                }
            }
            "write" => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| WriteResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                let out = build_edit_result_from_write_result(&path, input.as_ref());
                assert_eq!(encoded(&out), bytes(&row["out"]), "{line}");
            }
            "summary" => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| EditResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                assert_eq!(
                    summarize_edit_result(input.as_ref()),
                    s(&row["with"]),
                    "{line}"
                );
                assert_eq!(
                    summarize_edit_result_without_path(input.as_ref()),
                    s(&row["without"]),
                    "{line}"
                );
                match (edit_result_without_path(input.as_ref()), &row["stripped"]) {
                    (None, Value::Null) => {}
                    (Some(got), want) => assert_eq!(encoded(&got), bytes(want), "{line}"),
                    (None, _) => panic!("{line}"),
                }
            }
            _ => {
                let input = (!row["nil"].as_bool().unwrap()).then(|| {
                    ExecClientControlMessage::decode(bytes(&row["in"]).as_slice()).unwrap()
                });
                assert_eq!(
                    hidden_write_control_error(input.as_ref()),
                    s(&row["out"]),
                    "{line}"
                );
            }
        }
    }
    assert_eq!(rows, 1142);
}

#[test]
fn read_data_limits() {
    assert!(decode_read_data_as_editable_text(&vec![b'a'; READ_BINARY_CONTENT_LIMIT]).is_ok());
    assert_eq!(
        decode_read_data_as_editable_text(&vec![b'a'; READ_BINARY_CONTENT_LIMIT + 1]),
        Err("Read returned binary data larger than 32768 bytes".into())
    );
    assert_eq!(
        decode_read_data_as_editable_text(&[0xff]),
        Err("Read returned binary data that is not valid UTF-8 text".into())
    );
    assert_eq!(decode_read_data_as_editable_text(b"ok"), Ok("ok".into()));
}
