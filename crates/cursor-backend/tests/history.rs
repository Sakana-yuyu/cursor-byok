//! Runs the operations Go's history store was recorded doing and compares the
//! files byte for byte, with the current time masked.

use std::fs;
use std::path::PathBuf;

use cursor_backend::history::{
    ConversationFile, ConversationFileStore, HistoryEntry, StoreError, without_canceled_turns,
};
use cursor_proto::agent::v1::AgentMode;
use regex::Regex;
use serde_json::{Value, json, value::RawValue};

/// A directory of its own, removed afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("cursor-history-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

struct Mask(Regex, Regex);

impl Mask {
    fn new() -> Self {
        Self(
            Regex::new(r#""20(2[4-9]|[3-9]\d)-[0-9T:.+-]+Z?""#).unwrap(),
            Regex::new(r"\b1[7-9]\d{11}\b").unwrap(),
        )
    }

    fn apply(&self, text: &str) -> String {
        let text = self.0.replace_all(text, r#""NOW""#);
        self.1.replace_all(&text, r#""NOW""#).into_owned()
    }
}

fn entries(value: &Value) -> Vec<HistoryEntry> {
    let entry = |row: &Value| {
        let mut row = row.clone();
        let payload = row["payload"].take();
        row.as_object_mut().unwrap().remove("payload");
        let mut entry: HistoryEntry = serde_json::from_value(row).unwrap();
        entry.payload = Some(RawValue::from_string(text(&payload).to_owned()).unwrap());
        entry
    };
    value.as_array().unwrap().iter().map(entry).collect()
}

/// The entries as Go's `json.Marshal` writes them.
fn marshal(entries: &[HistoryEntry]) -> String {
    let compact = serde_json::to_string(entries).unwrap();
    unindented(&compact)
}

/// Strips layout outside strings and escapes what Go escapes, as compacting a
/// raw payload does there.
fn unindented(json: &str) -> String {
    let (mut out, mut in_string, mut escaped) = (String::new(), false, false);
    for c in json.chars() {
        if in_string {
            match c {
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                c => out.push(c),
            }
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if !c.is_ascii_whitespace() {
            in_string = c == '"';
            out.push(c);
        }
    }
    out
}

fn mutate(mutation: &Value, conversation: &mut ConversationFile) -> Result<(), StoreError> {
    if let Some(status) = mutation.get("status") {
        conversation.current_loop_status = text(status).into();
    }
    if let Some(id) = mutation.get("request_id") {
        conversation.current_request_id = text(id).into();
    }
    if let Some(turn) = mutation.get("turn_seq") {
        conversation.current_turn_seq = turn.as_i64().unwrap();
    }
    if mutation.get("times").is_some() {
        let at = |text: &str| {
            let at =
                time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339);
            cursor_backend::history::Timestamp(at.unwrap())
        };
        conversation.created_at = at("2019-01-02T03:04:05Z");
        conversation.updated_at = at("2020-03-04T05:06:07Z");
    }
    if mutation.get("rewind").is_some() {
        conversation.next_turn_seq = 1;
        conversation.next_entry_seq = 1;
    }
    if let Some(plan) = mutation.get("plan_text") {
        conversation.current_plan_text = text(plan).into();
    }
    match mutation.get("fail") {
        Some(_) => Err(StoreError::Entry("invalid argument".into())),
        None => Ok(()),
    }
}

#[test]
fn the_store_writes_what_go_writes() {
    let mask = Mask::new();
    let golden = include_str!("golden/history.jsonl");
    for (scenario, line) in golden.lines().enumerate() {
        let steps: Vec<Value> = serde_json::from_str(line).unwrap();
        let scratch = Scratch::new(&scenario.to_string());
        let store = ConversationFileStore::new(&scratch.0);
        for (number, step) in steps.iter().enumerate() {
            let at = format!("scenario {scenario}, step {number}, {}", step["op"]);
            let id = text(&step["id"]);
            let mut actual = step.clone();
            let fields = actual.as_object_mut().unwrap();
            for key in ["error", "result", "state.json", "context.json"] {
                fields.remove(key);
            }
            let outcome: Result<Option<ConversationFile>, StoreError> = match text(&step["op"]) {
                "create" => {
                    let mode = AgentMode::try_from(step["mode"].as_i64().unwrap() as i32).unwrap();
                    store.create(id, mode).map(Some)
                }
                "load" => store.load(id),
                "append" => store
                    .append(id, entries(&step["entries"]))
                    .map(|(found, added)| {
                        actual["added"] = mask.apply(&marshal(&added)).into();
                        found
                    }),
                "append_if" => {
                    let keep = step["keep"].as_bool().unwrap();
                    let new = entries(&step["entries"]);
                    let appended = store.append_if(id, keep, |_| new);
                    actual["appended"] = (*appended.as_ref().unwrap_or(&false)).into();
                    appended.map(|_| None)
                }
                "save" => {
                    let source: Option<ConversationFile> = step
                        .get("source")
                        .map(|source| serde_json::from_str(text(source)).unwrap());
                    store
                        .save_with_entries(id, source.as_ref(), entries(&step["entries"]))
                        .map(Some)
                }
                "update" => store
                    .update_meta(id, |found| mutate(&step["mutation"], found))
                    .map(Some),
                "replace" => store
                    .replace_entries(id, entries(&step["entries"]), |found| {
                        mutate(&step["mutation"], found)
                    })
                    .map(Some),
                "list" => store.list_ids().map(|ids| {
                    actual["ids"] = ids.into();
                    None
                }),
                _ => {
                    let directory = scratch.0.join(id.trim());
                    if !id.trim().is_empty() && !id.contains(['/', '\\']) && directory.exists() {
                        let path = directory.join(text(&step["name"]));
                        fs::write(path, text(&step["body"])).unwrap();
                    }
                    Ok(None)
                }
            };
            match outcome {
                Ok(found) => {
                    actual["result"] = found.map_or(Value::Null, |found| {
                        let meta = unindented(&serde_json::to_string(&found).unwrap());
                        json!({
                            "meta": mask.apply(&meta),
                            "count": found.entries.len(),
                        })
                    });
                }
                Err(error) => {
                    // Go reports what the callback returned.
                    let message = error.to_string();
                    actual["error"] = match message.as_str() {
                        "invalid argument" => "invalid argument".into(),
                        _ => message.into(),
                    };
                }
            }
            let trimmed = id.trim();
            if !trimmed.is_empty() && !trimmed.contains(['/', '\\']) {
                for name in ["state.json", "context.json"] {
                    if let Ok(body) = fs::read_to_string(scratch.0.join(trimmed).join(name)) {
                        actual[name] = mask.apply(&body).into();
                    }
                }
            }
            for key in [
                "error",
                "result",
                "added",
                "appended",
                "ids",
                "state.json",
                "context.json",
            ] {
                assert_eq!(
                    actual.get(key),
                    step.get(key),
                    "{at}, {key}\nrust: {}\ngo:   {}",
                    actual.get(key).map_or("absent", text),
                    step.get(key).map_or("absent", text),
                );
            }
        }
    }
}

fn entry(kind: &str, payload: &str) -> HistoryEntry {
    HistoryEntry {
        turn_seq: 1,
        request_id: "r1".into(),
        kind: kind.into(),
        payload: Some(RawValue::from_string(payload.into()).unwrap()),
        ..HistoryEntry::default()
    }
}

/// Absolute paths differ by system, so these have no recording.
#[test]
fn the_transcripts_folder_comes_from_the_request_context() {
    let scratch = Scratch::new("folder");
    let store = ConversationFileStore::new(&scratch.0);
    let base = std::env::temp_dir();
    let wanted = base.join("agent-transcripts");
    let context = |folder: PathBuf| {
        let payload = json!({"env": {"agentTranscriptsFolder": folder}});
        entry("request_context", &payload.to_string())
    };
    let added = vec![
        context(base.join("elsewhere")),
        context(PathBuf::from("agent-transcripts")),
        context(
            base.join("x")
                .join("..")
                .join(".")
                .join("agent-transcripts"),
        ),
    ];
    let (found, _) = store.append("c1", added).unwrap();
    let found = found.unwrap().agent_transcripts_folder;
    assert_eq!(PathBuf::from(found), wanted);
}

#[test]
fn an_id_cannot_leave_the_history_directory() {
    let scratch = Scratch::new("ids");
    let store = ConversationFileStore::new(&scratch.0);
    for id in ["..", " . ", "a/b"] {
        assert!(
            matches!(store.load(id), Err(StoreError::BadConversationId)),
            "{id:?}"
        );
    }
    assert!(!scratch.0.exists());
}

#[test]
fn concurrent_appends_all_land() {
    let scratch = Scratch::new("threads");
    let store = ConversationFileStore::new(&scratch.0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..5 {
                    store
                        .append("c1", vec![entry("user_message", "{}")])
                        .unwrap();
                }
            });
        }
    });
    let found = store.load("c1").unwrap().unwrap();
    let mut numbers: Vec<i64> = found.entries.iter().map(|entry| entry.seq).collect();
    numbers.sort();
    assert_eq!(numbers, (1..=40).collect::<Vec<_>>());
}

#[test]
fn canceled_turns_are_cut_from_what_the_model_sees_as_in_go() {
    for (number, line) in include_str!("golden/replay.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let all = entries(&row["entries"]);
        let kept: Vec<i64> = without_canceled_turns(&all).iter().map(|e| e.seq).collect();
        let expected: Vec<i64> = serde_json::from_value(row["kept"].clone()).unwrap();
        assert_eq!(kept, expected, "case {number}");
    }
}

/// Go-written files are already tidy, so only a hand-made one shows this.
#[test]
fn plan_keys_are_trimmed_on_load() {
    let scratch = Scratch::new("tidy");
    let store = ConversationFileStore::new(&scratch.0);
    store.create("c1", AgentMode::Agent).unwrap();
    let path = scratch.0.join("c1").join("state.json");
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    state["current_plans"] = json!({" p ": {"path": "x"}, "": {"path": "y"}});
    fs::write(&path, state.to_string()).unwrap();
    let found = store.load("c1").unwrap().unwrap();
    let plans: Vec<_> = found.current_plans.iter().collect();
    assert_eq!(plans.len(), 1);
    assert_eq!((plans[0].0.as_str(), plans[0].1.id.as_str()), ("p", "p"));
}
