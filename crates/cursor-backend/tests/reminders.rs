//! Replays recorded reminders and compares them with Go.

use cursor_backend::model::types::{Message, ToolCall, ToolFunction};
use cursor_backend::reminders::*;
use cursor_proto::agent::v1::AgentMode;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn replay(value: &Value) -> Vec<Message> {
    value
        .as_array()
        .map(|items| items.iter().map(message).collect())
        .unwrap_or_default()
}

fn message(item: &Value) -> Message {
    let calls = item["calls"].as_array().cloned().unwrap_or_default();
    Message {
        role: s(&item["role"]),
        name: s(&item["name"]),
        tool_call_id: s(&item["id"]),
        content: s(&item["content"]),
        tool_calls: calls
            .iter()
            .map(|call| ToolCall {
                id: s(&call[0]),
                function: ToolFunction {
                    name: s(&call[1]),
                    arguments: s(&call[2]),
                },
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn matches_go() {
    let mut rows = 0;
    let mut injected = 0;
    for line in include_str!("golden/reminders.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            // The asset now comes from the embedded copy inside `inject`;
            // the recorded row only documents what Go read.
            "plan_asset" => {}
            "intent" => {
                let input = s(&row["in"]);
                assert_eq!(latest_user_intent_text(&input), s(&row["out"]), "{line}");
                assert_eq!(current_user_request_text(&input), s(&row["req"]), "{line}");
            }
            "wrap" => assert_eq!(
                wrap_system_reminder(&s(&row["in"])),
                s(&row["out"]),
                "{line}"
            ),
            "session" => {
                assert_eq!(normalize_debug_session_id(&s(&row["in"])), s(&row["out"]));
                assert_eq!(debug_server_endpoint(&s(&row["in"])), s(&row["endpoint"]));
            }
            "debug_id" => assert_eq!(
                debug_session_id(&s(&row["a"]), &s(&row["b"]), &s(&row["c"])),
                s(&row["out"]),
                "{line}"
            ),
            "render" => assert_eq!(
                render_debug_system_reminder(&s(&row["tpl"]), &s(&row["sid"]), &s(&row["log"])),
                s(&row["out"]),
                "{line}"
            ),
            _ => {
                let mode = AgentMode::try_from(row["mode"].as_i64().unwrap() as i32)
                    .unwrap_or(AgentMode::Unspecified);
                // The child flag spells what Go reads off the conversation:
                // a non-empty subagent type name.
                let conversation = row["child"].as_bool().unwrap().then(|| {
                    cursor_backend::history::ConversationFile {
                        subagent_type_name: "explore".into(),
                        ..Default::default()
                    }
                });
                let got = inject(
                    mode,
                    conversation.as_ref(),
                    &replay(&row["replay"]),
                    &s(&row["latest"]),
                );
                injected += 1;
                let want: Vec<String> = row["system"].as_array().unwrap().iter().map(s).collect();
                assert_eq!(got.system_parts, want, "{line}");
                let contexts = row["contexts"].as_array().unwrap();
                assert_eq!(got.contexts.len(), contexts.len(), "{line}");
                for (got, want) in got.contexts.iter().zip(contexts) {
                    assert_eq!(got.source, s(&want["source"]), "{line}");
                    assert_eq!(s(&want["role"]), "user", "{line}");
                    // The debug reminder's log path carries the machine's
                    // working directory — the recorder's differs from the
                    // test's. The path prefix glued to `.cursor` is the only
                    // machine-dependent part, so it is normalized away.
                    assert_eq!(
                        normalize_log_path(&got.content),
                        normalize_log_path(&s(&want["content"])),
                        "{line}"
                    );
                }
            }
        }
    }
    assert_eq!(rows, 1664);
    assert!(injected > 1000);
}

#[test]
fn an_existing_plan_adds_a_reminder() {
    let without = system_parts(AgentMode::Plan, false);
    let with = system_parts(AgentMode::Plan, true);
    assert_eq!(with.len(), without.len() + 1);
    assert!(
        with.last()
            .unwrap()
            .starts_with("A current plan already exists.")
    );
    assert_eq!(
        system_parts(AgentMode::Ask, true),
        system_parts(AgentMode::Ask, false)
    );
}

/// The debug log path carries the machine's working directory, which the
/// golden cannot know. A path is the run of non-space characters glued to
/// `.cursor`; cutting that run normalizes recorder and test machine alike
/// while leaving prose mentions of `.cursor` untouched.
fn normalize_log_path(text: &str) -> String {
    let mut out = String::new();
    let mut index = 0;
    while let Some(found) = text[index..].find(".cursor") {
        let end = index + found;
        let mut start = end;
        while start > index {
            let byte = text.as_bytes()[start - 1];
            if byte.is_ascii_whitespace() || matches!(byte, b'`' | b'"' | b'\'') {
                break;
            }
            start -= 1;
        }
        out.push_str(&text[index..start]);
        out.push_str(".cursor");
        index = end + ".cursor".len();
    }
    out.push_str(&text[index..]);
    out
}

#[test]
fn debug_mode_reads_the_initial_asset_without_prior_entries() {
    let conversation = cursor_backend::history::ConversationFile::default();
    let reminders = debug_mode_reminders(&conversation);
    assert!(reminders.system_parts.is_empty());
    assert_eq!(reminders.contexts.len(), 1);
    assert_eq!(reminders.contexts[0].source, "debug_mode_reminder");
    assert!(
        reminders.contexts[0].content.contains("DEBUG MODE"),
        "the initial asset text"
    );
}

#[test]
fn debug_mode_switches_to_the_continuing_asset_once_seen() {
    let entry = cursor_backend::history::HistoryEntry {
        kind: "prompt_context".into(),
        payload: serde_json::value::RawValue::from_string(
            r#"{"source":"debug_mode_reminder","role":"user","content":"x"}"#.into(),
        )
        .ok(),
        ..Default::default()
    };
    let conversation = cursor_backend::history::ConversationFile {
        entries: vec![entry],
        ..Default::default()
    };
    let initial = debug_mode_reminders(&cursor_backend::history::ConversationFile::default());
    let continuing = debug_mode_reminders(&conversation);
    assert_ne!(
        initial.contexts[0].content, continuing.contexts[0].content,
        "a conversation that already carries the reminder gets the continuing asset"
    );
}

#[test]
fn debug_mode_fills_the_session_placeholders() {
    let conversation = cursor_backend::history::ConversationFile {
        current_request_id: "req 1".into(),
        ..Default::default()
    };
    let reminders = debug_mode_reminders(&conversation);
    let content = &reminders.contexts[0].content;
    assert!(
        content.contains("http://127.0.0.1:7337/ingest/req-1"),
        "the session id is normalized into the endpoint, got: {}",
        &content[..content.len().min(600)]
    );
    assert!(!content.contains("{{DEBUG_SESSION_ID}}"));
    assert!(!content.contains("{{DEBUG_LOG_PATH}}"));
    assert!(!content.contains("{{DEBUG_SERVER_ENDPOINT}}"));
}

#[test]
fn debug_mode_gets_no_attention_reminders() {
    // Go returns the debug reminders directly — the user's request is not
    // echoed after them.
    let conversation = cursor_backend::history::ConversationFile::default();
    let got = inject(
        AgentMode::Debug,
        Some(&conversation),
        &[],
        "please fix the bug",
    );
    assert_eq!(got.contexts.len(), 1);
    assert_eq!(got.contexts[0].source, "debug_mode_reminder");
}
