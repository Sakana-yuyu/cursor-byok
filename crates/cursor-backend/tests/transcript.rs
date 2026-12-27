//! Writes the transcripts Go wrote for the same history, byte for byte.

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use cursor_backend::history::transcript::{self, keep_appended_turn_end};
use cursor_backend::history::{ConversationFile, ConversationFileStore, HistoryEntry};
use cursor_proto::agent::v1::AgentMode;
use serde_json::{Value, value::RawValue};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("cursor-transcript-{}-{name}", std::process::id()));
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

fn entries(value: &Value, folder: Option<&str>) -> Vec<HistoryEntry> {
    let entry = |row: &Value| {
        let mut row = row.clone();
        let payload = row["payload"].take();
        row.as_object_mut().unwrap().remove("payload");
        let mut entry: HistoryEntry = serde_json::from_value(row).unwrap();
        let mut payload = text(&payload).to_owned();
        if let Some(folder) = folder {
            let escaped = serde_json::to_string(folder).unwrap();
            payload = payload.replace("@FOLDER@", &escaped[1..escaped.len() - 1]);
        }
        entry.payload = Some(RawValue::from_string(payload).unwrap());
        entry
    };
    value.as_array().unwrap().iter().map(entry).collect()
}

#[test]
fn the_projection_is_what_go_projects() {
    let golden = include_str!("golden/transcript.jsonl");
    let (mut written, mut failed) = (0, 0);
    for (number, line) in golden.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let conversation = ConversationFile {
            entries: entries(&row["entries"], None),
            ..Default::default()
        };
        for (key, latest) in [("plain", false), ("latest", true)] {
            let actual = transcript::project(&conversation, latest);
            let failure = row[format!("{key}_err")].as_bool().unwrap();
            assert_eq!(actual.is_err(), failure, "row {number}, {key}: {actual:?}");
            if let Ok(actual) = actual {
                assert_eq!(
                    String::from_utf8(actual).unwrap(),
                    text(&row[key]),
                    "row {number}, {key}\n{line}"
                );
                written += usize::from(!text(&row[key]).is_empty());
            } else {
                failed += 1;
            }
        }
    }
    // The recording must have exercised both outcomes.
    assert!(written > 1000 && failed > 300, "{written} {failed}");
}

#[test]
fn the_files_on_disk_are_what_go_writes() {
    let golden = include_str!("golden/transcript_store.jsonl");
    for (scenario, line) in golden.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let scratch = Scratch::new(&scenario.to_string());
        let folder = scratch.0.join("project").join("agent-transcripts");
        let store = ConversationFileStore::new(scratch.0.join("history"));
        let id = text(&row["id"]);
        store.create(id, AgentMode::Agent).unwrap();
        let path = folder.join(id.trim()).join(format!("{}.jsonl", id.trim()));
        for (number, step) in row["steps"].as_array().unwrap().iter().enumerate() {
            let at = format!("scenario {scenario}, step {number}, {}", step["op"]);
            match text(&step["op"]) {
                "append" => {
                    let new = entries(&step["entries"], Some(&folder.to_string_lossy()));
                    let _ = store.append(id, new);
                }
                "external" => {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let mut file = fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(&path)
                        .unwrap();
                    file.write_all(text(&step["line"]).as_bytes()).unwrap();
                }
                "sync_all" => store.sync_transcripts(),
                "remove" => {
                    let _ = fs::remove_file(&path);
                }
                other => panic!("{other}"),
            }
            let actual = fs::read(&path)
                .ok()
                .map(|bytes| String::from_utf8(bytes).unwrap());
            let expected = step["file"].as_str().map(str::to_owned);
            assert_eq!(actual, expected, "{at}\n{line}");
        }
    }
}

#[test]
fn only_a_transcripts_folder_has_a_path() {
    let base = std::env::temp_dir();
    let folder = base.join("agent-transcripts");
    let folder = folder.to_str().unwrap();
    let path = transcript::path(folder, " c1 ").unwrap();
    assert_eq!(
        path,
        base.join("agent-transcripts").join("c1").join("c1.jsonl")
    );
    assert!(transcript::path("agent-transcripts", "c1").is_err());
    assert!(transcript::path(base.to_str().unwrap(), "c1").is_err());
    assert!(transcript::path(folder, "..").is_err());
    assert!(transcript::path(folder, "a/b").is_err());
    assert!(transcript::path(folder, " ").is_err());
}

#[test]
fn a_turn_end_added_by_cursor_is_kept_only_when_it_is_new() {
    let scratch = Scratch::new("kept");
    fs::create_dir_all(&scratch.0).unwrap();
    let path = scratch.0.join("t.jsonl");
    let ended = r#"{"type":"turn_ended","status":"success"}"#;
    let said = r#"{"role":"user","message":{"content":[{"type":"text","text":"hi"}]}}"#;
    fs::write(&path, format!("{said}\n{ended}\n")).unwrap();
    let kept = keep_appended_turn_end(&path, format!("{said}\n").into_bytes());
    assert_eq!(
        String::from_utf8(kept).unwrap(),
        format!("{said}\n{ended}\n")
    );
    let same = format!("{said}\n{ended}\n").into_bytes();
    assert_eq!(keep_appended_turn_end(&path, same.clone()), same);
    let missing = keep_appended_turn_end(&scratch.0.join("none"), b"x".to_vec());
    assert_eq!(missing, b"x");
}

#[test]
fn what_cursor_appended_is_kept_only_as_the_last_line_and_as_it_was() {
    let scratch = Scratch::new("last");
    fs::create_dir_all(&scratch.0).unwrap();
    let path = scratch.0.join("t.jsonl");
    let ended = br#"{"type":"turn_ended","status":"success"}"#;
    let said = br#"{"role":"user","message":{"content":[{"type":"text","text":"hi"}]}}"#;
    let join = |lines: &[&[u8]]| lines.join(&b'\n');

    // Two ends, but the last line says something else.
    let mut file = join(&[ended, ended, said]);
    file.push(b'\n');
    fs::write(&path, &file).unwrap();
    assert_eq!(keep_appended_turn_end(&path, Vec::new()), b"");

    // The projection has no final newline: one is put in before the line.
    fs::write(&path, join(&[said, ended, b""])).unwrap();
    assert_eq!(
        keep_appended_turn_end(&path, said.to_vec()),
        join(&[said, ended, b""])
    );

    // Bytes that are not UTF-8 do not make the line unreadable, and it is
    // kept as it was, apart from the spaces around it.
    let odd = b"{\"type\":\"turn_ended\",\"note\":\"\xff\"}";
    let mut spaced = b"  ".to_vec();
    spaced.extend_from_slice(odd);
    spaced.extend_from_slice(b" \t\n\n");
    fs::write(&path, &spaced).unwrap();
    assert_eq!(keep_appended_turn_end(&path, Vec::new()), join(&[odd, b""]));
}
