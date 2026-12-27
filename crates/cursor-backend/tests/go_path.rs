//! Go's file path rules, against what Go's `path/filepath` answered on Windows.
#![cfg(windows)]

use cursor_backend::go_path::{clean, glob, is_abs, join, matches, rel, volume_name};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn make_tree(root: &std::path::Path) {
    for file in [
        "a.txt",
        "b.go",
        "sub/c.go",
        "sub/deep/d.go",
        "sub/deep/e.txt",
        "Mixed.TXT",
        "x[y].txt",
        "dir with space/f.txt",
        "ab.txt",
        "sub/ab",
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("data {file}\nsecond line\n")).unwrap();
    }
    std::fs::create_dir_all(root.join("empty")).unwrap();
}

#[test]
fn file_paths_match_go() {
    let base = std::env::temp_dir().join(format!("go-path-test-{}", std::process::id()));
    // Go's test folder holds nothing but the one folder it worked in.
    std::fs::create_dir_all(base.join("001")).unwrap();
    let root = cursor_backend::go_path::eval_symlinks(&base.join("001").to_string_lossy()).unwrap();
    make_tree(std::path::Path::new(&root));
    let mut rows = 0;
    for line in include_str!("golden/go_path.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match text(&row["op"]) {
            "clean" => {
                let path = text(&row["in"]);
                assert_eq!(clean(path), text(&row["out"]), "{row}");
                assert_eq!(is_abs(path), row["abs"] == true, "{row}");
                assert_eq!(volume_name(path), text(&row["vol"]), "{row}");
            }
            "join" => {
                let parts: Vec<&str> = row["in"].as_array().unwrap().iter().map(text).collect();
                assert_eq!(join(&parts), text(&row["out"]), "{row}");
            }
            "rel" => match rel(text(&row["base"]), text(&row["target"])) {
                Ok(out) => {
                    assert!(row["err"].is_null(), "{row}");
                    assert_eq!(out, text(&row["out"]), "{row}");
                }
                Err(message) => assert_eq!(message, text(&row["err"]), "{row}"),
            },
            "match" => {
                let got = matches(text(&row["pattern"]), text(&row["name"]));
                if row["err"] == true {
                    assert!(got.is_err(), "{row}");
                } else {
                    assert_eq!(got, Ok(row["out"] == true), "{row}");
                }
            }
            "glob" => {
                let pattern = text(&row["pattern"]);
                let full = match pattern {
                    "\\*" | "..\\*" | "[" | "[a" | "sub\\[" | "nonexistent\\[a"
                    | "nonexistent\\*\\[" | "sub\\deep\\[" => format!("{root}\\{pattern}"),
                    other => join(&[&root, other]),
                };
                let got = glob(&full);
                if row["err"] == true {
                    assert!(got.is_err(), "{row}");
                } else {
                    let got: Vec<String> = got
                        .unwrap()
                        .into_iter()
                        .map(|m| m.replace(&root, "<ROOT>"))
                        .collect();
                    let want: Vec<String> = row["out"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| text(v).to_string())
                        .collect();
                    assert_eq!(got, want, "{row}");
                }
            }
            other => panic!("unknown op {other}"),
        }
    }
    std::fs::remove_dir_all(&base).unwrap();
    assert!(rows > 1400, "only {rows} rows");
}
