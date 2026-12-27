//! The Shell an inspect subagent may use, against what Go let through.

use cursor_backend::readonly_shell::apply;
use serde_json::Value;

const DECODE_ERROR: &str = "decode Shell args: invalid tool arguments JSON: ";
const DETAIL_FREE: [&str; 1] = ["json: cannot unmarshal"];

#[test]
fn readonly_shell_matches_go() {
    let workspaces: Vec<String> = ["C:\\Work\\Proj", "/home/u/proj/", " ", "D:/Other"]
        .map(String::from)
        .into();
    let mut rows = 0;
    for line in include_str!("golden/readonly_shell.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let (args, paths) = if row["args"] == "nows" {
            (r#"{"command":"ps","working_directory":"/x"}"#, Vec::new())
        } else {
            (row["args"].as_str().unwrap(), workspaces.clone())
        };
        let got = apply(args, &paths);
        let want_err = row
            .get("err")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty());
        match (got, want_err) {
            (Ok(out), None) => assert_eq!(out, row["out"].as_str().unwrap_or(""), "{row}"),
            // the wording of a JSON syntax error is each parser's own
            (Err(error), Some(want))
                if want.starts_with(DECODE_ERROR)
                    && !DETAIL_FREE.iter().any(|d| want.contains(d)) =>
            {
                assert!(error.starts_with(DECODE_ERROR), "{row}: {error}");
            }
            (Err(error), Some(want)) => assert_eq!(error, want, "{row}"),
            (got, want) => panic!("{got:?} vs {want:?}: {row}"),
        }
    }
    assert_eq!(rows, 287);
}
