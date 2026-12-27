//! Replays recorded cache scenarios and compares the results with Go.

use std::time::Duration;

use cursor_backend::history::Timestamp;
use cursor_backend::model::types::Message;
use cursor_backend::provider_cache::*;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn base() -> Timestamp {
    Timestamp(OffsetDateTime::parse("2024-03-01T00:00:00Z", &Rfc3339).unwrap())
}

fn at(seconds: i64) -> Timestamp {
    Timestamp(base().0 + time::Duration::seconds(seconds))
}

fn request(value: &Value) -> CacheKeyRequest {
    CacheKeyRequest {
        conversation_id: value["conversation_id"].as_str().unwrap().into(),
        model_id: value["model_id"].as_str().unwrap().into(),
        model_source: value["model_source"].as_str().unwrap().into(),
        mode: value["mode"].as_i64().unwrap() as i32,
        thinking_effort: value["thinking_effort"].as_str().unwrap().into(),
        stable_message_count: value["stable_message_count"].as_i64().unwrap(),
        max_tokens: value["max_tokens"].as_i64().unwrap(),
        requested_context_window_tokens: value["requested_context_window_tokens"].as_i64().unwrap(),
        context_window_tokens: value["context_window_tokens"].as_i64().unwrap(),
        messages: serde_json::from_value::<Vec<Message>>(value["messages"].clone())
            .unwrap_or_default(),
        tools: value["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| t.as_str().unwrap().to_string())
            .collect(),
        request_body_override: value["request_body_override"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }
}

fn facts(event: &Value) -> EventFacts {
    EventFacts {
        kind: match event["kind"].as_str().unwrap() {
            "text" => EventKind::TextDelta,
            "tool" => EventKind::ToolActivity,
            "finished" => EventKind::TurnFinished,
            "error" => EventKind::ProviderError,
            _ => EventKind::Other,
        },
        finish_reason: event["finish_reason"].as_str().unwrap().into(),
        has_tool_invocation: event["invocation"].as_bool().unwrap_or(false),
        has_error: event["err"].as_bool().unwrap_or(false),
        input_tokens: event["in"].as_i64().unwrap(),
        output_tokens: event["out"].as_i64().unwrap(),
    }
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/provider_cache.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        match row["kind"].as_str().unwrap() {
            "key" => assert_eq!(
                provider_cache_key(&request(&row["req"])),
                row["key"].as_str().unwrap(),
                "row {n}"
            ),
            "norm" => assert_eq!(
                normalize_max_tokens(row["in"].as_i64().unwrap()),
                row["out"].as_i64().unwrap(),
                "row {n}"
            ),
            "finish" => {
                let reason = row["reason"].as_str().unwrap();
                assert_eq!(
                    is_truncation_finish_reason(reason),
                    row["trunc"].as_bool().unwrap(),
                    "row {n}"
                );
                assert_eq!(
                    is_policy_blocked_finish_reason(reason),
                    row["policy"].as_bool().unwrap(),
                    "row {n}"
                );
            }
            "recorder" => {
                let mut recorder = StreamRecorder::<()>::default();
                for event in row["events"].as_array().unwrap() {
                    recorder.record((), &facts(event));
                }
                assert_eq!(
                    recorder.completed_cleanly(),
                    row["clean"].as_bool().unwrap(),
                    "row {n}"
                );
                assert_eq!(recorder.max_input_tokens, row["max_in"].as_i64().unwrap());
                assert_eq!(recorder.max_output_tokens, row["max_out"].as_i64().unwrap());
                assert_eq!(recorder.events.len() as u64, row["n"].as_u64().unwrap());
            }
            "store" => {
                let ttl = row["ttl"].as_u64().unwrap();
                let settings = StoreSettings {
                    ttl: Duration::from_secs(ttl),
                    persist: false,
                };
                let mut store = ResponseCacheStore::<String>::new(None);
                for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
                    let here = format!("row {n} op {i}");
                    let now = at(op["at"].as_i64().unwrap());
                    let key = op["key"].as_str().unwrap();
                    if op["op"] == "put" {
                        let entry = CacheEntry {
                            events: vec![op["ev"].as_str().unwrap().to_string()],
                            saved_input_tokens: op["tok"].as_i64().unwrap(),
                            saved_output_tokens: op["tok"].as_i64().unwrap() * 2,
                            expires_at: Timestamp(now.0 + time::Duration::seconds(ttl as i64)),
                            last_access_at: now,
                        };
                        store.put(key, entry, op["max"].as_i64().unwrap(), now, &settings);
                    } else {
                        let got = store.get(key, now, &settings);
                        assert_eq!(got.is_some(), op["hit"].as_bool().unwrap(), "{here}");
                        if let Some(entry) = got {
                            assert_eq!(entry.events[0], op["ev"].as_str().unwrap(), "{here}");
                            assert_eq!(entry.saved_input_tokens, op["tok"].as_i64().unwrap());
                            assert_eq!(entry.last_access_at, at(op["access"].as_i64().unwrap()));
                        }
                    }
                    let order: Vec<&str> = op["order"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|k| k.as_str().unwrap())
                        .collect();
                    assert_eq!(store.order(), order, "{here}");
                    assert_eq!(store.len() as u64, op["len"].as_u64().unwrap(), "{here}");
                }
            }
            other => panic!("unknown row kind {other}"),
        }
    }
}

fn settings(persist: bool) -> StoreSettings {
    StoreSettings {
        ttl: Duration::from_secs(60),
        persist,
    }
}

fn entry(event: &str, last: Timestamp, expires: Timestamp) -> CacheEntry<String> {
    CacheEntry {
        events: vec![event.into()],
        saved_input_tokens: 1,
        saved_output_tokens: 2,
        expires_at: expires,
        last_access_at: last,
    }
}

#[test]
fn tool_invocation_counts_as_output_but_does_not_decide_by_itself() {
    let mut recorder = StreamRecorder::<u8>::default();
    let mut event = facts(
        &json!({"kind": "other", "finish_reason": "", "in": 0, "out": 0, "invocation": true}),
    );
    recorder.record(1, &event);
    event.kind = EventKind::TurnFinished;
    event.has_tool_invocation = false;
    event.finish_reason = "stop".into();
    recorder.record(2, &event);
    assert!(recorder.completed_cleanly());
}

#[test]
fn disk_round_trip_renews_and_orders() {
    let dir = std::env::temp_dir().join(format!("provider-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("sub").join("cache.json");
    let now = at(1000);
    {
        let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
        store.put(
            "old",
            entry("o", at(10), at(2000)),
            10,
            now,
            &settings(true),
        );
        store.put(
            "new",
            entry("n", at(900), at(1500)),
            10,
            now,
            &settings(true),
        );
        store.put(
            "zero",
            entry("z", Timestamp::default(), at(1500)),
            10,
            now,
            &settings(true),
        );
        assert!(store.needs_flush());
        store.flush(now, &settings(true));
        assert!(!store.needs_flush());
    }
    // A new store reads the file back; an entry without a last hit is the
    // oldest.
    let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
    assert!(store.get("old", at(1000), &settings(true)).is_some());
    assert_eq!(store.order(), ["zero", "new", "old"].map(String::from));
    // The limit counts from the last hit, so a longer one keeps an entry the
    // shorter one would have let go.
    let long = StoreSettings {
        ttl: Duration::from_secs(10_000),
        persist: true,
    };
    let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
    assert!(store.get("new", at(1400), &long).is_some());
    assert!(store.get("new", at(5000), &long).is_some());
    // What expired before the file was read is not brought back.
    let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
    assert!(store.get("new", at(1600), &long).is_none());
    // A damaged or other-version file gives nothing.
    std::fs::write(&path, "{\"version\":2,\"entries\":{}}").unwrap();
    assert!(load_from_disk::<String>(&path, now).is_empty());
    std::fs::write(&path, "not json").unwrap();
    assert!(load_from_disk::<String>(&path, now).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn turning_persistence_off_drops_unsaved_changes() {
    let dir = std::env::temp_dir().join(format!("provider-cache-off-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("cache.json");
    let now = at(10);
    let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
    store.put("a", entry("a", now, at(100)), 5, now, &settings(true));
    assert!(store.needs_flush());
    store.put("b", entry("b", now, at(100)), 5, now, &settings(false));
    assert!(!store.needs_flush());
    store.flush(now, &settings(false));
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn expired_entries_leave_when_read() {
    let mut store = ResponseCacheStore::<String>::new(None);
    store.put("a", entry("a", at(0), at(5)), 5, at(0), &settings(false));
    assert!(store.get("a", at(5), &settings(false)).is_some());
    assert!(store.get("a", at(6), &settings(false)).is_none());
    assert!(store.is_empty());
    assert!(store.order().is_empty());
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("provider-cache-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn persistence_switch_clears_unsaved_flag_for_good() {
    let dir = temp("switch");
    let now = at(10);
    let mut store = ResponseCacheStore::<String>::new(Some(dir.join("c.json")));
    store.put("a", entry("a", now, at(100)), 5, now, &settings(true));
    assert!(store.get("a", now, &settings(false)).is_some());
    // Back on: what was only in memory while it was off is not "unsaved".
    assert!(store.get("a", now, &settings(true)).is_some());
    assert!(!store.needs_flush());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flush_writes_only_when_something_changed() {
    let dir = temp("clean");
    let path = dir.join("c.json");
    let now = at(10);
    let mut store = ResponseCacheStore::<String>::new(Some(path.clone()));
    store.flush(now, &settings(true));
    assert!(!path.exists());
    store.put("a", entry("a", now, at(100)), 5, now, &settings(true));
    store.flush(now, &settings(true));
    assert!(path.exists());
    std::fs::remove_file(&path).unwrap();
    store.flush(now, &settings(true));
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_write_stays_unsaved() {
    let dir = temp("fail");
    let blocker = dir.join("file");
    std::fs::write(&blocker, "x").unwrap();
    let now = at(10);
    let mut store = ResponseCacheStore::<String>::new(Some(blocker.join("c.json")));
    store.put("a", entry("a", now, at(100)), 5, now, &settings(true));
    store.flush(now, &settings(true));
    assert!(store.needs_flush());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_skips_other_versions_and_empty_entries() {
    let dir = temp("load");
    let path = dir.join("c.json");
    let entry = |events: &str| {
        format!(
            "{{\"events\":{events},\"savedInputTokens\":1,\"savedOutputTokens\":2,\"expiresAt\":\"2024-03-01T01:00:00Z\",\"lastAccessAt\":\"2024-03-01T00:00:00Z\"}}"
        )
    };
    let body = |version: i64| {
        format!(
            "{{\"version\":{version},\"savedAt\":\"2024-03-01T00:00:00Z\",\"entries\":{{\"full\":{},\"empty\":{}}}}}",
            entry("[\"e\"]"),
            entry("[]")
        )
    };
    std::fs::write(&path, body(2)).unwrap();
    assert!(load_from_disk::<String>(&path, at(0)).is_empty());
    std::fs::write(&path, body(1)).unwrap();
    let loaded = load_from_disk::<String>(&path, at(0));
    assert_eq!(loaded.keys().collect::<Vec<_>>(), ["full"]);
    // Expired by the time it is read.
    assert!(load_from_disk::<String>(&path, at(7200)).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_entries_beat_the_disk_copy() {
    let dir = temp("memory");
    let path = dir.join("c.json");
    let now = at(10);
    let mut first = ResponseCacheStore::<String>::new(Some(path.clone()));
    first.put("a", entry("disk", now, at(100)), 5, now, &settings(true));
    first.flush(now, &settings(true));
    // Written while persistence was off, then it is switched on.
    let mut store = ResponseCacheStore::<String>::new(Some(path));
    store.put("a", entry("memory", now, at(100)), 5, now, &settings(false));
    let got = store.get("a", now, &settings(true)).unwrap();
    assert_eq!(got.events, ["memory"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reading_an_expired_entry_marks_the_cache_unsaved() {
    let dir = temp("expire");
    let now = at(10);
    let mut store = ResponseCacheStore::<String>::new(Some(dir.join("c.json")));
    store.put("a", entry("a", now, at(20)), 5, now, &settings(true));
    store.flush(now, &settings(true));
    assert!(!store.needs_flush());
    assert!(store.get("a", at(30), &settings(true)).is_none());
    assert!(store.needs_flush());
    let _ = std::fs::remove_dir_all(&dir);
}
