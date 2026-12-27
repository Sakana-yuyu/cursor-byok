//! Replays recorded usage-file scenarios and compares the file and lookups with Go.

use cursor_backend::usage_store::*;
use cursor_core::historymetrics::ProviderSpendScope;
use serde_json::Value;

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("usage-store-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn event(value: &Value) -> Event {
    serde_json::from_value(value.clone()).unwrap()
}

fn scope(value: &Value) -> ProviderSpendScope {
    ProviderSpendScope {
        all_stations: value["allStations"].as_bool().unwrap(),
        station: value["station"].as_str().unwrap().to_owned(),
        start_unix_ms: value["startUnixMs"].as_i64().unwrap(),
        end_unix_ms: value["endUnixMs"].as_i64().unwrap(),
    }
}

#[test]
fn scenarios_match_go() {
    let mut count = 0;
    for (n, line) in include_str!("golden/usage_store.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let root = temp_root(&n.to_string());
        let store = UsageStore::new(root.to_str().unwrap());
        for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
            let want = &row["results"][i];
            let name = op["op"].as_str().unwrap();
            let at = format!("scenario {n} op {i} ({name})");
            match name {
                "upsert" => {
                    let result = store.upsert_event(event(&op["event"]));
                    assert_eq!(result.is_err(), want.as_bool().unwrap(), "{at}");
                }
                "flush" => {
                    assert_eq!(store.flush().is_err(), want.as_bool().unwrap(), "{at}");
                }
                "clear" => {
                    let result = store.clear_provider_spend(&scope(&op["scope"]));
                    assert_eq!(result.is_err(), want.as_bool().unwrap(), "{at}");
                }
                "reset" => {
                    assert_eq!(store.reset().is_err(), want.as_bool().unwrap(), "{at}");
                }
                _ => {
                    let result = store.lookup_event(op["needle"].as_str().unwrap());
                    assert_eq!(result.is_err(), want["err"].as_bool().unwrap(), "{at}");
                    let got = match result.unwrap() {
                        Some(found) => serde_json::json!({"event": found, "err": false}),
                        None => serde_json::json!({"found": false, "err": false}),
                    };
                    assert_eq!(&got, want, "{at}");
                }
            }
            count += 1;
        }
        assert_eq!(
            store.pending_len() as u64,
            row["pending"].as_u64().unwrap(),
            "scenario {n}"
        );
        let got = std::fs::read(root.join("usage.json")).ok().map(|body| {
            let mut doc: Value = serde_json::from_slice(&body).unwrap();
            doc.as_object_mut().unwrap().remove("updated_at");
            doc
        });
        match (&got, &row["doc"]) {
            (None, Value::Null) => {}
            (Some(got), want) => assert_eq!(got, want, "scenario {n} file"),
            (None, _) => panic!("scenario {n}: file missing"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
    assert!(count > 1000);
}

fn provider_event(id: &str, input: i64) -> Event {
    Event {
        event_id: id.into(),
        input_tokens: input,
        ..Event::default()
    }
}

#[test]
fn recent_events_keep_only_the_newest_ten_thousand() {
    let root = temp_root("limit");
    let store = UsageStore::new(root.to_str().unwrap());
    for i in 0..(RECENT_EVENT_LIMIT + 120) {
        store
            .upsert_event(provider_event(&format!("e{i}"), 1))
            .unwrap();
    }
    store.flush().unwrap();
    let doc: Value =
        serde_json::from_slice(&std::fs::read(root.join("usage.json")).unwrap()).unwrap();
    let recent = doc["recent_events"].as_array().unwrap();
    assert_eq!(recent.len(), RECENT_EVENT_LIMIT);
    assert_eq!(
        recent[0]["event_id"],
        format!("e{}", RECENT_EVENT_LIMIT + 119)
    );
    assert_eq!(doc["totals"]["provider_calls"], RECENT_EVENT_LIMIT + 120);
    // The oldest event fell out of the list, so repeating it counts again.
    store.upsert_event(provider_event("e0", 1)).unwrap();
    store.flush().unwrap();
    let doc: Value =
        serde_json::from_slice(&std::fs::read(root.join("usage.json")).unwrap()).unwrap();
    assert_eq!(doc["totals"]["provider_calls"], RECENT_EVENT_LIMIT + 121);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_full_batch_is_written_at_once() {
    let root = temp_root("batch");
    let store = UsageStore::new(root.to_str().unwrap());
    for i in 0..WRITE_MAX_BATCH - 1 {
        let queued = store
            .upsert_event(provider_event(&format!("e{i}"), 1))
            .unwrap();
        assert_eq!(queued, Queued::Waiting);
    }
    assert!(!root.join("usage.json").exists());
    let queued = store.upsert_event(provider_event("last", 1)).unwrap();
    assert_eq!(queued, Queued::Flushed);
    assert!(root.join("usage.json").exists());
    assert_eq!(store.pending_len(), 0);
    assert_eq!(
        store.upsert_event(provider_event("  ", 1)).unwrap(),
        Queued::Nothing
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_old_file_without_a_version_keeps_only_the_newest_events() {
    let root = temp_root("legacy");
    std::fs::create_dir_all(&root).unwrap();
    let events: Vec<Value> = (0..RECENT_EVENT_LIMIT + 5)
        .map(|i| serde_json::json!({"event_id": format!("old{i}"), "at": "2025-01-01T00:00:00Z"}))
        .collect();
    let body = serde_json::json!({"recent_events": events});
    std::fs::write(root.join("usage.json"), body.to_string()).unwrap();
    let store = UsageStore::new(root.to_str().unwrap());
    store.upsert_event(provider_event("new", 1)).unwrap();
    store.flush().unwrap();
    let doc: Value =
        serde_json::from_slice(&std::fs::read(root.join("usage.json")).unwrap()).unwrap();
    assert_eq!(doc["schema_version"], 1);
    let recent = doc["recent_events"].as_array().unwrap();
    assert_eq!(recent.len(), RECENT_EVENT_LIMIT);
    assert_eq!(recent[0]["event_id"], "new");
    assert_eq!(
        recent[RECENT_EVENT_LIMIT - 1]["event_id"],
        format!("old{}", RECENT_EVENT_LIMIT - 2)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_disk_that_keeps_failing_loses_only_the_oldest_waiting_events() {
    let root = temp_root("failing");
    // A file where the folder should be: every write fails.
    std::fs::write(&root, b"x").unwrap();
    let store = UsageStore::new(root.to_str().unwrap());
    for i in 0..PENDING_HARD_LIMIT {
        let _ = store.upsert_event(provider_event(&format!("e{i}"), 1));
    }
    assert_eq!(store.pending_len(), PENDING_HARD_LIMIT / 2);
    let _ = std::fs::remove_file(&root);
}
