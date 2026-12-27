//! Replays recorded stdio-start helpers and compares them with Go.

use cursor_backend::mcp_runtime::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/mcp_runtime.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {n}");
        match row["kind"].as_str().unwrap() {
            "stderr" => {
                let mut buffer = StderrBuffer::new(row["limit"].as_u64().unwrap() as usize);
                for chunk in strings(&row["writes"]) {
                    buffer.write(chunk.as_bytes());
                }
                assert_eq!(buffer.text(), s(&row["text"]), "{at}");
                assert_eq!(buffer.suffix(), s(&row["suffix"]), "{at}");
            }
            "split" => assert_eq!(split_list(&s(&row["in"])), strings(&row["out"]), "{at}"),
            "env" => {
                let env = strings(&row["env"]);
                let key = s(&row["key"]);
                assert_eq!(
                    env_lookup(&env, &key),
                    row["ok"].as_bool().unwrap().then(|| s(&row["val"])),
                    "{at}"
                );
                assert_eq!(set_env_value(&env, &key, "N"), strings(&row["set"]), "{at}");
            }
            "merge" => assert_eq!(
                merge_path_lists(&s(&row["a"]), &s(&row["b"])),
                s(&row["out"]),
                "{at}"
            ),
            "names" => assert_eq!(
                executable_names(&s(&row["cmd"]), &s(&row["ext"])),
                strings(&row["out"]),
                "{at}"
            ),
            "look" => {
                let go_root = s(&row["root"]);
                let root =
                    std::env::temp_dir().join(format!("mcprt-rs-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                for d in ["d1", "d2", "d3"] {
                    std::fs::create_dir_all(root.join(d)).unwrap();
                }
                std::fs::create_dir_all(root.join("d1").join("tooldir.exe")).unwrap();
                for f in strings(&row["files"]) {
                    std::fs::write(root.join(&f), "x").unwrap();
                }
                let root_text = root.to_string_lossy().into_owned();
                let parts: Vec<String> = strings(&row["path_parts"])
                    .iter()
                    .map(|p| p.replace(&go_root, &root_text))
                    .collect();
                let mut env = vec![format!("PATH={}", parts.join(";"))];
                if row["env_has_ext"].as_bool().unwrap() {
                    env.push(s(&row["pathext"]));
                }
                let got = look_path_in_env(&s(&row["cmd"]), &env);
                let want = row["ok"].as_bool().unwrap().then(|| s(&row["out"]));
                assert_eq!(
                    got.map(|g| g.replace(&root_text, "ROOT")),
                    want.map(|w| w.replace(&go_root, "ROOT")),
                    "{at}"
                );
                let _ = std::fs::remove_dir_all(&root);
            }
            other => panic!("unknown row kind {other}"),
        }
    }
}

#[cfg(windows)]
#[test]
fn names_fold_case_on_windows() {
    // Simple case folding links the long s to s, and the Kelvin sign to k.
    assert_eq!(env_lookup(&["\u{17f}=1".into()], "S"), Some("1".into()));
    assert_eq!(env_lookup(&["\u{212a}=1".into()], "k"), Some("1".into()));
    assert_eq!(env_lookup(&["a=1".into()], "ab"), None);
}

#[test]
fn relative_folders_in_path_are_skipped() {
    // Made inside the working folder so that a relative path reaches it.
    let name = format!("mcprt-rel-{}", std::process::id());
    let dir = std::path::PathBuf::from(&name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin").join("tool.exe"), "x").unwrap();
    let env = vec![format!("PATH={name}/bin")];
    let found = look_path_in_env("tool.exe", &env);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found, None);
}
