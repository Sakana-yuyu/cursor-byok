//! Replays recorded shared-rule scenarios and compares the results with Go.

use std::path::Path;
use std::time::SystemTime;

use cursor_backend::user_rules::*;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn set_time(path: &Path, at: &str) {
    let at: SystemTime = OffsetDateTime::parse(at, &Rfc3339).unwrap().into();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(at).unwrap();
}

fn dump(store: &UserRuleStore) -> Value {
    let list = store.list();
    let prompt = store.system_prompt_section();
    let (text, total, visible) = prompt
        .as_ref()
        .map(|p| (p.text.clone(), p.total_files, p.visible_rules))
        .unwrap_or_default();
    let items: Vec<Value> = list
        .as_ref()
        .map(|records| {
            records
                .iter()
                .map(|r| json!({"id": r.id, "title": r.title, "filename": r.filename, "knowledge": r.knowledge, "created_at": r.created_at}))
                .collect()
        })
        .unwrap_or_default();
    json!({"list": items, "list_err": list.is_err(), "prompt": text, "total": total, "visible": visible, "prompt_err": prompt.is_err()})
}

fn same_json(got: &Value, want: &Value, at: &str) {
    // `list` is `null` in Go when empty.
    let mut want = want.clone();
    if want["list"].is_null() {
        want["list"] = json!([]);
    }
    // Rewritten files carry the time of the run.
    let mut got = got.clone();
    for value in [&mut got, &mut want] {
        for item in value["list"].as_array_mut().unwrap() {
            if !item["created_at"].as_str().unwrap().starts_with("2024-") {
                item["created_at"] = json!("now");
            }
        }
    }
    assert_eq!(got, want, "{at}");
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/user_rules.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let root = std::env::temp_dir().join(format!("user-rules-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = UserRuleStore::new(root.to_str().unwrap());
        for seed in row["seeds"].as_array().into_iter().flatten() {
            let path = root.join(format!("{}.md", seed["id"].as_str().unwrap()));
            std::fs::write(&path, seed["content"].as_str().unwrap()).unwrap();
            set_time(&path, seed["at"].as_str().unwrap());
        }
        if row["extras"].as_bool().unwrap() {
            std::fs::write(root.join("note.txt"), "ignored").unwrap();
            std::fs::create_dir_all(root.join("dir.md")).unwrap();
        }
        for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
            let want = &row["results"][i];
            let at = format!("scenario {n} op {i} {}", op["op"]);
            let content = op["content"].as_str().unwrap_or_default();
            match op["op"].as_str().unwrap() {
                "add" => {
                    let got = store.add(content, || panic!("{at}: expected an existing rule"));
                    assert_eq!(got.is_err(), want["err"].as_bool().unwrap(), "{at}");
                    if let Ok(record) = got {
                        assert_eq!(record.id, want["id"].as_str().unwrap(), "{at}");
                    }
                }
                "write" => {
                    let id = op["id"].as_str().unwrap().to_owned();
                    let got = store.add(content, || id.clone());
                    assert_eq!(got.is_err(), want["err"].as_bool().unwrap(), "{at}");
                    set_time(&root.join(format!("{id}.md")), op["at"].as_str().unwrap());
                }
                "update" => {
                    let got = store.update(op["id"].as_str().unwrap(), content);
                    assert_eq!(got.is_err(), want["err"].as_bool().unwrap(), "{at}");
                    let found = got.as_ref().ok().and_then(Option::as_ref);
                    assert_eq!(found.is_some(), want["found"].as_bool().unwrap(), "{at}");
                    if let Some(record) = found {
                        assert_eq!(record.id, want["id"].as_str().unwrap(), "{at}");
                        assert_eq!(
                            record.knowledge,
                            want["knowledge"].as_str().unwrap(),
                            "{at}"
                        );
                    }
                }
                "remove" => {
                    let got = store.remove(op["id"].as_str().unwrap());
                    assert_eq!(got.is_err(), want["err"].as_bool().unwrap(), "{at}");
                }
                _ => same_json(&dump(&store), want, &at),
            }
        }
        same_json(&dump(&store), &row["final"], &format!("scenario {n} final"));
        let mut files = serde_json::Map::new();
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            if entry.file_type().unwrap().is_file() {
                files.insert(
                    entry.file_name().to_str().unwrap().to_owned(),
                    Value::String(std::fs::read_to_string(entry.path()).unwrap()),
                );
            }
        }
        assert_eq!(Value::Object(files), row["files"], "scenario {n} files");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn ids_and_escaping() {
    assert_eq!(normalize_id(" a.md ").unwrap(), "a");
    assert!(normalize_id("").is_err());
    assert!(normalize_id(".md").is_err());
    assert!(normalize_id("a/b").is_err());
    assert!(normalize_id("a\\b").is_err());
    assert!(normalize_id("a..b").is_err());
    assert_eq!(
        escape_prompt_text("<a href=\"x\">&"),
        "&lt;a href=&quot;x&quot;&gt;&amp;"
    );
    let id = new_id();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert_ne!(id, new_id());
}

#[test]
fn a_new_rule_gets_a_generated_name() {
    let root = std::env::temp_dir().join(format!("user-rules-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = UserRuleStore::new(root.to_str().unwrap());
    let record = store.add("be kind", new_id).unwrap();
    assert_eq!(record.knowledge, "be kind");
    assert_eq!(record.filename, format!("{}.md", record.id));
    let again = store.add("be kind", || panic!("duplicate")).unwrap();
    assert_eq!(again.id, record.id);
    assert!(UserRuleStore::new("  ").list().is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn copies_collapse_and_ties_sort_by_name() {
    let root = std::env::temp_dir().join(format!("user-rules-copies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let at = "2024-01-01T00:00:00Z";
    for id in ["a", "b", "c", "d"] {
        let path = root.join(format!("{id}.md"));
        std::fs::write(&path, if id == "d" { "other" } else { "same" }).unwrap();
        set_time(&path, at);
    }
    let store = UserRuleStore::new(root.to_str().unwrap());
    let names: Vec<String> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|r| r.filename)
        .collect();
    assert_eq!(names, ["a.md", "d.md"]);
    // Changing b leaves a (the first copy) and drops the later copy c.
    let record = store.update("b", "changed").unwrap().unwrap();
    assert_eq!(record.knowledge, "changed");
    assert!(root.join("a.md").exists());
    assert!(root.join("b.md").exists());
    assert!(!root.join("c.md").exists());
    let _ = std::fs::remove_dir_all(&root);
}
