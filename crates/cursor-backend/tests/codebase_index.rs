//! Replays recorded index operations and compares results and file with Go.

use cursor_backend::codebase_index::*;
use cursor_backend::history::Timestamp;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn mask(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if (key.ends_with("_at") || key == "at")
                    && let Some(text) = item.as_str()
                {
                    if !["2024-", "2023-", "0001-"]
                        .iter()
                        .any(|p| text.starts_with(p))
                    {
                        *item = json!("NOW");
                    }
                    continue;
                }
                mask(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask),
        _ => {}
    }
}

fn masked<T: serde::Serialize>(value: &T) -> Value {
    let mut value = serde_json::to_value(value).unwrap();
    mask(&mut value);
    value
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_owned()
}

fn time_arg(text: &str) -> Timestamp {
    if text.is_empty() {
        Timestamp::default()
    } else {
        Timestamp(OffsetDateTime::parse(text, &Rfc3339).unwrap())
    }
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/codebase_index.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let root = std::env::temp_dir().join(format!("cbi-rec-{n}"));
        let _ = std::fs::remove_dir_all(&root);
        if row["preload"].as_bool().unwrap() {
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("index.json"),
                r#"{"schema_version":0,"indexes":{"old":{"index_id":"old","status":"ready"}},"events":[{"id":41,"index_id":"old","kind":"register"}]}"#,
            )
            .unwrap();
        }
        let store = CodebaseIndexStore::new(root.to_str().unwrap());
        for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
            let want = &row["results"][i];
            let at = format!("scenario {n} op {i} {}", op["op"]);
            let err = want["err"].as_bool().unwrap();
            match op["op"].as_str().unwrap() {
                "ensure" => {
                    let files: Vec<String> = op["files"]
                        .as_array()
                        .map(|f| f.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
                        .unwrap_or_default();
                    let mut record = IndexRecord {
                        index_id: s(op, "id"),
                        repo: s(op, "repo"),
                        target_dir: s(op, "dir"),
                        source: s(op, "source"),
                        files,
                        ..IndexRecord::default()
                    };
                    if op["with_state"].as_bool().unwrap() {
                        record.repository_state = Some(RepositoryState {
                            codebase_id: "c".into(),
                            repo: "sr".into(),
                            status: s(op, "state_status"),
                            last_sync_at: time_arg(&s(op, "state_sync_at")),
                            ..RepositoryState::default()
                        });
                    }
                    let got = store.ensure_indexed(record);
                    assert_eq!(got.is_err(), err, "{at}");
                    assert_eq!(masked(&got.unwrap()), want["rec"], "{at}");
                }
                "repo" => {
                    let got = store.ensure_repository_indexed(RepositoryState {
                        codebase_id: s(op, "id"),
                        status: s(op, "status"),
                        copy_task_handle: s(op, "handle"),
                        repo: s(op, "repo"),
                        target_dir: s(op, "dir"),
                        last_handshake_at: time_arg(&s(op, "hs")),
                        ..RepositoryState::default()
                    });
                    assert_eq!(got.is_err(), err, "{at}");
                    if let Ok(record) = got {
                        assert_eq!(masked(&record), want["rec"], "{at}");
                    }
                }
                "sync" => assert_eq!(
                    store
                        .mark_repository_sync_complete(&s(op, "id"), &s(op, "hash"))
                        .is_err(),
                    err,
                    "{at}"
                ),
                "copy" => assert_eq!(
                    store
                        .mark_repository_copy_complete(&s(op, "id"), &s(op, "hash"))
                        .is_err(),
                    err,
                    "{at}"
                ),
                "register" => {
                    let got = store.register_file(
                        &s(op, "index"),
                        &s(op, "req"),
                        FileRecord {
                            workspace_relative_path: s(op, "path"),
                            order: op["order"].as_i64().unwrap() as i32,
                            content_hash: s(op, "hash"),
                            stage: s(op, "stage"),
                            node_count: op["nodes"].as_i64().unwrap() as i32,
                            ..FileRecord::default()
                        },
                    );
                    assert_eq!(got.is_err(), err, "{at}");
                    if let Ok((file, event)) = got {
                        if want.get("file").is_some() {
                            assert_eq!(masked(&file), want["file"], "{at}");
                            assert_eq!(event.id, want["event"]["id"].as_i64().unwrap(), "{at}");
                        } else {
                            assert_eq!(event.id, want["id"].as_i64().unwrap(), "{at}");
                        }
                    }
                }
                "files" => {
                    let got = store.list_files(&s(op, "index"));
                    assert_eq!(got.is_err(), err, "{at}");
                    let mut files = masked(&got.unwrap_or_default());
                    let mut want_files = want["files"].clone();
                    for list in [&mut files, &mut want_files] {
                        if let Some(items) = list.as_array_mut() {
                            for item in items {
                                item.as_object_mut().unwrap().remove("node_count");
                            }
                        }
                    }
                    assert_eq!(
                        files,
                        if want_files.is_null() {
                            json!([])
                        } else {
                            want_files
                        },
                        "{at}"
                    );
                }
                "events" => {
                    let got = store.list_events(&s(op, "index"), op["after"].as_i64().unwrap());
                    assert_eq!(got.is_err(), err, "{at}");
                    let mut events = masked(&got.unwrap_or_default());
                    let mut want_events = want["events"].clone();
                    for list in [&mut events, &mut want_events] {
                        if let Some(items) = list.as_array_mut() {
                            for item in items {
                                item["file"].as_object_mut().map(|f| f.remove("node_count"));
                            }
                        }
                    }
                    assert_eq!(
                        events,
                        if want_events.is_null() {
                            json!([])
                        } else {
                            want_events
                        },
                        "{at}"
                    );
                }
                "deps" => assert_eq!(
                    store.mark_dependencies_ready(&s(op, "index")).is_err(),
                    err,
                    "{at}"
                ),
                _ => assert_eq!(
                    store.mark_topo_sort_ready(&s(op, "index")).is_err(),
                    err,
                    "{at}"
                ),
            }
        }
        let got = std::fs::read(root.join("index.json")).ok().map(|body| {
            let mut doc: Value = serde_json::from_slice(&body).unwrap();
            mask(&mut doc);
            doc
        });
        let mut want = row["doc"].clone();
        if let Some(doc) = got {
            assert_eq!(doc, want.take(), "scenario {n} file");
        } else {
            assert!(want.is_null(), "scenario {n}: file missing");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn ids_hashes_and_signals() {
    assert_eq!(stable_index_id("", "", &[]), "idx_local");
    assert_eq!(
        stable_index_id("r", " d ", &["z".into(), "a".into(), "".into()]),
        stable_index_id("r", "d", &["a".into(), "z".into()])
    );
    assert_eq!(content_hash(""), "");
    assert_eq!(content_hash("abc").len(), 64);
}

#[tokio::test]
async fn subscribers_are_told_once() {
    let root = std::env::temp_dir().join(format!("cbi-sub-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = CodebaseIndexStore::new(root.to_str().unwrap());
    let mut subscription = store.subscribe(" a ").unwrap();
    assert!(store.subscribe("").is_err());
    for path in ["x", "y"] {
        store
            .register_file(
                "a",
                "",
                FileRecord {
                    workspace_relative_path: path.into(),
                    ..FileRecord::default()
                },
            )
            .unwrap();
    }
    // Two registrations leave one notice.
    assert!(subscription.signal.try_recv().is_ok());
    assert!(subscription.signal.try_recv().is_err());
    store.unsubscribe(&subscription);
    store
        .register_file(
            "a",
            "",
            FileRecord {
                workspace_relative_path: "z".into(),
                ..FileRecord::default()
            },
        )
        .unwrap();
    assert!(subscription.signal.try_recv().is_err());
    let _ = std::fs::remove_dir_all(&root);
}

fn file(path: &str, order: i32) -> FileRecord {
    FileRecord {
        workspace_relative_path: path.into(),
        order,
        ..FileRecord::default()
    }
}

#[test]
fn registering_again_keeps_creation_time_and_position() {
    let root = std::env::temp_dir().join(format!("cbi-again-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = CodebaseIndexStore::new(root.to_str().unwrap());
    let (first, _) = store.register_file("a", "", file("x.go", 0)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let (second, _) = store.register_file("a", "", file("x.go", 0)).unwrap();
    assert_eq!(second.created_at, first.created_at);
    assert!(second.updated_at > first.updated_at);
    assert_eq!(second.order, 1);
    // Files with the same position are ordered by path; events by id.
    store.register_file("a", "r", file("b.go", 7)).unwrap();
    store.register_file("a", "r", file("a.go", 7)).unwrap();
    let names: Vec<String> = store
        .list_files("a")
        .unwrap()
        .into_iter()
        .map(|f| f.workspace_relative_path)
        .collect();
    assert_eq!(names, ["x.go", "a.go", "b.go"]);
    let ids: Vec<i64> = store
        .list_events("a", 1)
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids, [2, 3, 4]);
    assert_eq!(store.list_events("a", 4).unwrap().len(), 0);
    assert_eq!(store.list_events("b", 0).unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_the_newest_events_are_kept() {
    let root = std::env::temp_dir().join(format!("cbi-trim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let events: Vec<Value> = (1..=MAX_PERSISTED_EVENTS)
        .map(|i| json!({"id": i, "index_id": "a", "kind": "register"}))
        .collect();
    std::fs::write(
        root.join("index.json"),
        json!({"schema_version": 1, "indexes": {}, "events": events}).to_string(),
    )
    .unwrap();
    let store = CodebaseIndexStore::new(root.to_str().unwrap());
    store.register_file("a", "", file("x.go", 0)).unwrap();
    let kept = store.list_events("a", 0).unwrap();
    assert_eq!(kept.len(), MAX_PERSISTED_EVENTS);
    assert_eq!(kept[0].id, 2);
    assert_eq!(kept.last().unwrap().id, MAX_PERSISTED_EVENTS as i64 + 1);
    let _ = std::fs::remove_dir_all(&root);
}
