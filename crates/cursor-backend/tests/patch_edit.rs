//! Replays recorded PatchEdit logic and compares it with Go.

use cursor_backend::patch_edit::*;
use cursor_proto::agent::v1::{EditResult, ExecClientControlMessage, ReadResult};
use prost::Message;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn bytes(value: &Value) -> Vec<u8> {
    hex::decode(s(value)).unwrap()
}

fn fields(row: &Value) -> Args {
    Args {
        path: s(&row["path"]),
        old_string: s(&row["old"]),
        new_string: s(&row["new"]),
        new_string_set: row["new_set"].as_bool().unwrap(),
        replace_all: row["all"].as_bool().unwrap(),
        replace_all_set: row["all_set"].as_bool().unwrap(),
    }
}

/// Syntax errors read differently in serde, so only their start is compared.
fn same_error(got: &str, want: &str) -> bool {
    const SYNTAX: [&str; 1] = ["unexpected end of JSON input"];
    if SYNTAX.iter().any(|text| want.ends_with(text)) {
        return got.starts_with(&want[..want.len() - SYNTAX[0].len()]);
    }
    got == want
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/patch_edit.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "decode" => {
                let (got, outcome) = decode_args(&s(&row["raw"]));
                let want = row.get("err").map(s);
                match (&outcome, &want) {
                    (Ok(()), None) => {}
                    (Err(got), Some(want)) if got.starts_with("decode PatchEdit args failed: ") => {
                        assert!(
                            got == want
                                || (want.starts_with("decode PatchEdit args failed: ")
                                    && got.starts_with("decode PatchEdit args failed: ")
                                    && !want.contains("cannot unmarshal")),
                            "{line}: {got}"
                        );
                    }
                    (Err(got), Some(want)) => assert_eq!(got, want, "{line}"),
                    _ => panic!("{line}: {outcome:?}"),
                }
                if !outcome.as_ref().is_err_and(|e| e.starts_with("decode")) {
                    assert_eq!(got, fields(&row), "{line}");
                }
            }
            "args_json" => {}
            "roundtrip" => {
                let back = unmarshal_args(&s(&row["in"]));
                assert!(row["ok"].as_bool().unwrap() && back.is_ok(), "{line}");
                assert_eq!(back.unwrap(), fields(&row), "{line}");
            }
            "unmarshal" => {
                let got = unmarshal_args(&s(&row["raw"]));
                if row["ok"].as_bool().unwrap() {
                    assert_eq!(got.unwrap(), fields(&row), "{line}");
                } else {
                    assert!(same_error(&got.unwrap_err(), &s(&row["err"])), "{line}");
                }
            }
            "compute" => {
                let args = Args {
                    old_string: s(&row["old"]),
                    new_string: s(&row["new"]),
                    replace_all: row["all"].as_bool().unwrap(),
                    ..Default::default()
                };
                match (compute(&args, &s(&row["before"])), row.get("err")) {
                    (Err(got), Some(want)) => assert_eq!(got, s(want), "{line}"),
                    (Ok(got), None) => {
                        assert_eq!(got.after_content, s(&row["after"]), "{line}");
                        assert_eq!(got.diff_string, s(&row["diff"]), "{line}");
                        assert_eq!(got.lines_added as i64, row["added"].as_i64().unwrap());
                        assert_eq!(got.lines_removed as i64, row["removed"].as_i64().unwrap());
                        assert_eq!(got.message, s(&row["msg"]), "{line}");
                        assert_eq!(got.before_content, s(&row["before"]), "{line}");
                        assert_eq!(bounded_diff_string(&got.diff_string), s(&row["bounded"]));
                    }
                    other => panic!("{line}: {other:?}"),
                }
            }
            "extract" => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| ReadResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                let (text, ok, msg) = extract_complete_read_content(input.as_ref());
                assert_eq!(text, s(&row["text"]), "{line}");
                assert_eq!(ok, row["ok"].as_bool().unwrap(), "{line}");
                assert_eq!(msg, s(&row["msg"]), "{line}");
            }
            "append" => assert_eq!(
                append_message(&s(&row["a"]), &s(&row["b"])),
                s(&row["out"]),
                "{line}"
            ),
            "queue" => assert_eq!(queue_key(&s(&row["a"])), s(&row["out"]), "{line}"),
            "result" => {
                let input = (!row["nil"].as_bool().unwrap())
                    .then(|| EditResult::decode(bytes(&row["in"]).as_slice()).unwrap());
                let path = s(&row["path"]);
                assert_eq!(
                    summarize_result(&path, input.as_ref()),
                    s(&row["summary"]),
                    "{line}"
                );
                match (
                    compact_history_result(&path, input.as_ref()),
                    &row["compact"],
                ) {
                    (None, Value::Null) => {}
                    (Some(got), want) => assert_eq!(got.encode_to_vec(), bytes(want), "{line}"),
                    (None, _) => panic!("{line}"),
                }
            }
            _ => {
                let input = (!row["nil"].as_bool().unwrap()).then(|| {
                    ExecClientControlMessage::decode(bytes(&row["in"]).as_slice()).unwrap()
                });
                assert_eq!(
                    hidden_control_error(input.as_ref()),
                    s(&row["out"]),
                    "{line}"
                );
            }
        }
    }
    assert_eq!(rows, 181);
}

#[test]
fn args_json_matches_go() {
    for line in include_str!("golden/patch_edit.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if s(&row["kind"]) != "decode" || row.get("err").is_some() {
            continue;
        }
        let args = fields(&row);
        let next = include_str!("golden/patch_edit.jsonl")
            .lines()
            .skip_while(|other| *other != line)
            .nth(1)
            .unwrap();
        let next: Value = serde_json::from_str(next).unwrap();
        assert_eq!(args_json(&args), s(&next["args"]), "{line}");
    }
}

#[test]
fn success_path_is_trimmed_and_falls_back() {
    use cursor_proto::agent::v1::{EditSuccess, edit_result};
    let result = |path: &str| EditResult {
        result: Some(edit_result::Result::Success(EditSuccess {
            path: path.into(),
            ..Default::default()
        })),
    };
    assert_eq!(
        summarize_result("/f", Some(&result(" /a "))),
        r#"{"success":{"path":"/a"}}"#
    );
    assert_eq!(
        summarize_result(" /f ", Some(&result("  "))),
        r#"{"success":{"path":"/f"}}"#
    );
    let kept = compact_history_result("/f", Some(&result(" /a "))).unwrap();
    assert_eq!(kept, result("/a"));
}
