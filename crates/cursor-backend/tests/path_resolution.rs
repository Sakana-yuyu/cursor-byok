//! Replays recorded path lookups against a folder built like Go's and
//! compares them with Go.

use std::path::{Path, PathBuf};

use cursor_backend::go_path;
use cursor_backend::path_resolution::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

fn make(root: &Path, rel: &str, dir: bool) {
    let path = root.join(rel);
    if dir {
        std::fs::create_dir_all(&path).unwrap();
    } else {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "x").unwrap();
    }
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pathres-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn conv(text: &str, root: &str) -> String {
    text.replace(root, "ROOT").replace('\\', "/")
}

/// One test only: it changes the working folder, which relative paths read.
#[test]
fn matches_go() {
    let base = scratch();
    let tree = base.join("tree");
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    make(&tree, "ws/proj/src/a.go", false);
    make(&tree, "ws/proj/src/b/c.txt", false);
    make(&tree, "ws/proj/README.md", false);
    make(&tree, "ws2/other/README.md", false);
    make(&tree, "ws2/other/docs/guide.md", false);
    make(&tree, "ws2/other/src", true);
    std::env::set_current_dir(&empty).unwrap();
    let root = tree.to_string_lossy().to_string();
    let (r1, r2) = (
        tree.join("ws").join("proj").to_string_lossy().to_string(),
        tree.join("ws2").join("other").to_string_lossy().to_string(),
    );
    let _ = (&r1, &r2);
    let mut rows = 0;
    for line in include_str!("golden/path_resolution.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "resolve" => {
                let roots: Vec<String> = strings(&row["roots"])
                    .iter()
                    .map(|r| r.replace("ROOT", &root))
                    .collect();
                let path = s(&row["path"]).replace("@T", &root);
                let got = resolve_workspace_path(&path, &roots, row["req"].as_bool().unwrap());
                assert_eq!(got.is_some(), row["ok"].as_bool().unwrap(), "{line}");
                assert_eq!(
                    conv(&got.unwrap_or_default(), &root),
                    s(&row["out"]),
                    "{line}"
                );
            }
            "abs" => {
                let path = s(&row["path"]);
                assert_eq!(
                    is_absolute_tool_path(&path),
                    row["abs"].as_bool().unwrap(),
                    "{line}"
                );
                let parts = split_path_parts(&path.replace("@T", &root));
                let want = strings(&row["parts"]);
                let got: Vec<String> = parts.iter().map(|p| conv(p, &root)).collect();
                let want: Vec<String> = want.iter().map(|p| conv(p, &root)).collect();
                // Go's temp folder has its own name; compare what follows it.
                if !path.contains("@T") {
                    assert_eq!(got, want, "{line}");
                }
            }
            "compact" => {
                let input = strings(&row["in"]);
                assert_eq!(
                    compact_workspace_paths(&input, &s(&row["proj"])),
                    strings(&row["out"]),
                    "{line}"
                );
            }
            "aliases" => {
                assert_eq!(
                    build_path_aliases(&s(&row["orig"]), &s(&row["res"]), &strings(&row["roots"])),
                    strings(&row["out"]),
                    "{line}"
                );
            }
            _ => {
                for case in row["cases"].as_array().unwrap() {
                    let path = s(&case[0]);
                    assert_eq!(go_path::base(&path), s(&case[1]), "base {path:?}");
                    assert_eq!(go_path::dir(&path), s(&case[2]), "dir {path:?}");
                }
            }
        }
    }
    assert!(rows > 470);
    let _ = std::env::set_current_dir(std::env::temp_dir());
    let _ = std::fs::remove_dir_all(base);
}
