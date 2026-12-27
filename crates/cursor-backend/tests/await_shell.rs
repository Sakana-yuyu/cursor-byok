//! An AwaitShell call, against what Go answered.

use cursor_backend::await_shell::{
    Answer, Args, ClientResult, Shell, clamp_offset, client_args, decode_args, is_terminal_status,
    lossy, pattern_matched, runtime_ms, snapshot, truncate_output,
};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[test]
fn await_matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/await_shell.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "args" => match decode_args(text(&row["in"])) {
                Ok(args) => {
                    assert_eq!(args.shell_id, text(&row["shell"]), "{row}");
                    assert_eq!(args.task_id, text(&row["task"]), "{row}");
                    assert_eq!(args.pattern, text(&row["pattern"]), "{row}");
                    assert_eq!(
                        args.block_until_ms.is_some(),
                        row["has_block"] == true,
                        "{row}"
                    );
                    assert_eq!(
                        args.block_until_ms.unwrap_or(0),
                        row["block"].as_i64().unwrap_or(0),
                        "{row}"
                    );
                }
                Err(message) => {
                    let want = text(&row["err"]);
                    if want.contains("invalid character") {
                        assert!(
                            message.starts_with("decode AwaitShell args failed: "),
                            "{row}"
                        );
                    } else {
                        assert_eq!(message, want, "{row}");
                    }
                }
            },
            "pattern" => {
                let got = pattern_matched(text(&row["pattern"]), text(&row["output"]));
                assert_eq!(got.is_err(), row["has_err"] == true, "{row}");
                if let Ok((matched, found)) = got {
                    assert_eq!(matched, row["matched"] == true, "{row}");
                    assert_eq!(found.is_some(), row["has_text"] == true, "{row}");
                    assert_eq!(found.unwrap_or_default(), text(&row["text"]), "{row}");
                }
            }
            "trunc" => assert_eq!(
                lossy(&truncate_output(text(&row["in"]).as_bytes())),
                text(&row["out"]),
                "{row}"
            ),
            "clamp" => assert_eq!(
                clamp_offset(
                    row["offset"].as_i64().unwrap(),
                    row["len"].as_u64().unwrap() as usize
                ) as u64,
                row["out"].as_u64().unwrap(),
                "{row}"
            ),
            "runtime" => {
                let opt =
                    |key: &str, zero: &str| (row[zero] != true).then(|| row[key].as_i64().unwrap());
                assert_eq!(
                    runtime_ms(
                        opt("created", "created_zero"),
                        opt("completed", "completed_zero"),
                        1_000_000_000
                    ),
                    row["out"].as_u64().unwrap(),
                    "{row}"
                );
            }
            "terminal" => assert_eq!(
                is_terminal_status(text(&row["in"])),
                row["out"] == true,
                "{row}"
            ),
            "snapshot" => check_snapshot(&row),
            "error_result" => {
                let answer = Answer::error(text(&row["msg"]));
                assert_eq!(answer.to_json(), text(&row["json"]), "{row}");
                check_proto(
                    &row,
                    &answer,
                    &Args {
                        shell_id: String::new(),
                        task_id: String::new(),
                        block_until_ms: None,
                        pattern: String::new(),
                    },
                );
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert_eq!(rows, 103);
}

fn check_snapshot(row: &Value) {
    let a = &row["args"];
    let args = Args {
        shell_id: text(&a["shell"]).to_owned(),
        task_id: text(&a["task"]).to_owned(),
        block_until_ms: (a["has_block"] == true).then(|| a["block"].as_i64().unwrap()),
        pattern: text(&a["pattern"]).to_owned(),
    };
    let mut shell = row["state"].as_object().map(|s| {
        let opt = |key: &str, zero: &str| (s[zero] != true).then(|| s[key].as_i64().unwrap());
        Shell {
            status: text(&s["status"]).to_owned(),
            exit_code: (s["has_exit"] == true).then(|| s["exit"].as_i64().unwrap() as i32),
            stdout: text(&s["stdout"]).as_bytes().to_vec(),
            stderr: text(&s["stderr"]).as_bytes().to_vec(),
            await_stdout_offset: s["so"].as_i64().unwrap().max(0) as usize,
            await_stderr_offset: s["se"].as_i64().unwrap().max(0) as usize,
            created_at_ms: opt("created", "created_zero"),
            completed_at_ms: opt("completed", "completed_zero"),
        }
    });
    let answer = snapshot(&args, shell.as_mut(), 1_000_000_000);
    same_json(&answer.to_json(), text(&row["json"]), row);
    if let Some(shell) = shell {
        assert_eq!(
            shell.await_stdout_offset as u64,
            row["after_so"].as_u64().unwrap(),
            "{row}"
        );
        assert_eq!(
            shell.await_stderr_offset as u64,
            row["after_se"].as_u64().unwrap(),
            "{row}"
        );
    }
    check_proto(row, &answer, &args);
}

fn check_proto(row: &Value, answer: &Answer, args: &Args) {
    let client = client_args(args);
    assert_eq!(client.task_id, text(&row["await_task"]), "{row}");
    assert_eq!(
        client.block_until_ms.is_some(),
        row["await_has_block"] == true,
        "{row}"
    );
    assert_eq!(
        client.block_until_ms.unwrap_or(0) as u64,
        row["await_block"].as_u64().unwrap(),
        "{row}"
    );
    assert_eq!(
        client.regex.is_some(),
        row["await_has_regex"] == true,
        "{row}"
    );
    assert_eq!(
        client.regex.unwrap_or_default(),
        text(&row["await_regex"]),
        "{row}"
    );
    match (answer.client_result(), text(&row["proto"])) {
        (ClientResult::Error(message), "error") => {
            assert_eq!(message, text(&row["proto_error"]), "{row}")
        }
        (
            ClientResult::Complete {
                progress,
                exit_code,
            },
            "complete",
        ) => {
            check_progress(row, &progress);
            assert_eq!(exit_code.is_some(), row["p_has_exit"] == true, "{row}");
            assert_eq!(
                exit_code.unwrap_or(0) as i64,
                row["p_exit"].as_i64().unwrap(),
                "{row}"
            );
        }
        (ClientResult::StillRunning(progress), "running") => check_progress(row, &progress),
        (got, want) => panic!("{got:?} vs {want}: {row}"),
    }
}

fn check_progress(row: &Value, progress: &cursor_backend::await_shell::Progress) {
    assert_eq!(progress.task_id, text(&row["p_task"]), "{row}");
    assert_eq!(
        progress.runtime_ms,
        row["p_runtime"].as_u64().unwrap(),
        "{row}"
    );
    assert_eq!(
        progress.output_length,
        row["p_len"].as_u64().unwrap(),
        "{row}"
    );
    assert_eq!(
        progress.regex_requested,
        row["p_regex_req"] == true,
        "{row}"
    );
    assert_eq!(
        progress.regex_match.is_some(),
        row["p_has_match"] == true,
        "{row}"
    );
    assert_eq!(
        progress.regex_match.clone().unwrap_or_default(),
        text(&row["p_match"]),
        "{row}"
    );
}

/// Equal, except that a pattern error is worded by the regex library.
fn same_json(got: &str, want: &str, row: &Value) {
    const BAD: &str = "invalid AwaitShell pattern: ";
    let (mut got_value, mut want_value): (Value, Value) = (
        serde_json::from_str(got).unwrap(),
        serde_json::from_str(want).unwrap(),
    );
    if want_value["message"]
        .as_str()
        .is_some_and(|m| m.starts_with(BAD))
    {
        assert!(
            got_value["message"].as_str().unwrap_or("").starts_with(BAD),
            "{row}"
        );
        got_value["message"] = Value::Null;
        want_value["message"] = Value::Null;
    } else {
        assert_eq!(got, want, "{row}");
    }
    assert_eq!(got_value, want_value, "{row}");
}

#[test]
fn an_error_with_no_words_still_says_something() {
    let say = |message: &str| match Answer::error(message).client_result() {
        ClientResult::Error(text) => text,
        other => panic!("{other:?}"),
    };
    assert_eq!(say("  "), "unknown or expired shell_id");
    assert_eq!(say(""), "unknown or expired shell_id");
    assert_eq!(say("  why  "), "why");
}
