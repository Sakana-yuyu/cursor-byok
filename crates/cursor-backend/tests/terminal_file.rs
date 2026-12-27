//! A terminal file, against what Go made of it.

use cursor_backend::terminal_file::{State, parse, refresh, unquote};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn state_of(value: &Value) -> State {
    State {
        command: text(&value["cmd"]).to_string(),
        working_directory: text(&value["cwd"]).to_string(),
        pid: value["pid"].as_u64().map(|v| v as u32),
        status: text(&value["status"]).to_string(),
        exit_code: value["exit"].as_i64().map(|v| v as i32),
        stdout: text(&value["out"]).to_string(),
        stderr: text(&value["err"]).to_string(),
        created_at_ms: value["created"].as_i64().filter(|v| *v != 0),
        last_activity_ms: value["last"].as_i64().filter(|v| *v != 0),
        completed_at_ms: value["done"].as_i64().filter(|v| *v != 0),
    }
}

/// Go marks a time it took from the clock as "now".
fn time_is(want: &Value, got: Option<i64>, now: i64, row: &Value) {
    match want {
        Value::Null => assert_eq!(got, None, "{row}"),
        Value::String(_) => assert_eq!(got, Some(now), "{row}"),
        other => assert_eq!(got, other.as_i64(), "{row}"),
    }
}

#[test]
fn terminal_files_match_go() {
    let now = 1_900_000_000_000;
    let mut rows = 0;
    for line in include_str!("golden/terminal_file.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "parse" => {
                let got = parse(text(&row["in"]));
                assert_eq!(got.cwd, text(&row["cwd"]), "{row}");
                assert_eq!(got.command, text(&row["command"]), "{row}");
                assert_eq!(got.output, text(&row["output"]), "{row}");
                assert_eq!(got.started_at_ms, row["started"].as_i64(), "{row}");
                assert_eq!(got.ended_at_ms, row["ended"].as_i64(), "{row}");
                assert_eq!(got.pid.map(u64::from), row["pid"].as_u64(), "{row}");
                assert_eq!(got.exit_code.map(i64::from), row["exit"].as_i64(), "{row}");
            }
            "path" => {
                // Go ran on Windows, so only there does a drive path count as absolute.
                if cfg!(windows) {
                    let got = cursor_backend::terminal_file::file_path(
                        text(&row["folder"]),
                        text(&row["id"]),
                    );
                    assert_eq!(got.is_some(), row["ok"] == true, "{row}");
                    if let Some(path) = got {
                        let name = path.file_name().unwrap().to_string_lossy().into_owned();
                        assert_eq!(name, text(&row["name"]), "{row}");
                    }
                }
            }
            "refresh" => {
                let snapshot = parse(text(&row["file"]));
                let before = row["state"]["none"] != true;
                let start = before.then(|| state_of(&row["state"]));
                let got = refresh(start, &snapshot, now);
                let want = &row["out_state"];
                assert_eq!(got.command, text(&want["cmd"]), "{row}");
                assert_eq!(got.working_directory, text(&want["cwd"]), "{row}");
                assert_eq!(got.status, text(&want["status"]), "{row}");
                assert_eq!(got.stdout, text(&want["out"]), "{row}");
                assert_eq!(got.stderr, text(&want["err"]), "{row}");
                assert_eq!(got.pid.map(u64::from), want["pid"].as_u64(), "{row}");
                assert_eq!(got.exit_code.map(i64::from), want["exit"].as_i64(), "{row}");
                time_is(&want["created"], got.created_at_ms, now, &row);
                time_is(&want["last"], got.last_activity_ms, now, &row);
                time_is(&want["done"], got.completed_at_ms, now, &row);
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(rows >= 235, "only {rows} rows");
}

#[test]
fn unquote_reads_go_literals() {
    assert_eq!(unquote(r#""a\tb""#).as_deref(), Some("a\tb"));
    assert_eq!(unquote("`raw\\n`").as_deref(), Some("raw\\n"));
    assert_eq!(unquote("'x'").as_deref(), Some("x"));
    assert_eq!(unquote("'xy'"), None);
    assert_eq!(unquote("x"), None);
    assert_eq!(unquote("\""), None);
    assert_eq!(unquote(r#""\q""#), None);
    assert_eq!(unquote(r#""\xff""#).as_deref(), Some("\u{fffd}"));
}

#[test]
fn reading_a_file_skips_what_is_missing_or_empty() {
    let dir = std::env::temp_dir().join(format!("terminal-file-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let folder = dir.to_string_lossy().into_owned();
    assert!(cursor_backend::terminal_file::read(&folder, "7").is_none());
    std::fs::write(dir.join("7.txt"), "").unwrap();
    assert!(cursor_backend::terminal_file::read(&folder, "7").is_none());
    std::fs::write(dir.join("7.txt"), "---\npid: 3\n---\nhi\n").unwrap();
    let snapshot = cursor_backend::terminal_file::read(&folder, " 7 ").unwrap();
    assert_eq!((snapshot.pid, snapshot.output.as_str()), (Some(3), "hi"));
    assert!(cursor_backend::terminal_file::read(&folder, "x").is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}
