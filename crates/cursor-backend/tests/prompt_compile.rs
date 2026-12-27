//! What a conversation compiles into, against Go's `DefaultPromptCompiler`
//! with the tool catalog and the prompt assets built in.

use cursor_backend::delegated_prepare::Compiler;
use cursor_backend::history::{ConversationFile, HistoryEntry, RequestPrefix};
use cursor_backend::model::types::Message;
use cursor_backend::prompt_compile::{DefaultCompiler, Sections};
use cursor_proto::agent::v1::AgentMode;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn entry(row: &Value) -> HistoryEntry {
    let payload = text(&row["payload"]);
    HistoryEntry {
        seq: row["seq"].as_i64().unwrap_or(0),
        turn_seq: row["turn_seq"].as_i64().unwrap_or(0),
        request_id: text(&row["request_id"]),
        role: text(&row["role"]),
        kind: text(&row["kind"]),
        tool_call_id: text(&row["tool_call_id"]),
        payload: (!payload.is_empty())
            .then(|| serde_json::value::RawValue::from_string(payload).unwrap()),
        ..HistoryEntry::default()
    }
}

#[test]
fn compile_matches_go() {
    let golden = include_str!("golden/prompt_compile.jsonl");
    let mut checked = 0;
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let context = format!(
            "{} mode {} sub {:?} model {:?}",
            text(&row["conv"]),
            row["mode"],
            text(&row["sub"]),
            text(&row["model"])
        );
        let mut conversation = ConversationFile {
            entries: row["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(entry)
                .collect(),
            next_turn_seq: row["next_turn_seq"].as_i64().unwrap(),
            current_turn_seq: row["current_turn_seq"].as_i64().unwrap(),
            current_request_id: text(&row["current_request_id"]),
            subagent_type_name: text(&row["sub"]),
            ..ConversationFile::default()
        };
        if let Some(prefix) = row.get("prefix") {
            conversation.latest_request_prefix = Some(RequestPrefix {
                request_id: text(&prefix["request_id"]),
                replay_message_count: prefix["count"].as_i64().unwrap(),
                ..RequestPrefix::default()
            });
        }
        let compiler = DefaultCompiler {
            today: text(&row["today"]),
            sections: Sections {
                custom: text(&row["custom"]),
                ..Sections::default()
            },
        };
        let mode = AgentMode::try_from(row["mode"].as_i64().unwrap() as i32)
            .unwrap_or(AgentMode::Unspecified);
        let ours = compiler.compile(&conversation, mode, "text", &text(&row["model"]));
        if row.get("error").is_some() {
            assert!(ours.is_err(), "{context}: Go failed, we did not");
            checked += 1;
            continue;
        }
        let ours = ours.unwrap_or_else(|error| panic!("{context}: {error}"));
        let tools: Vec<String> = ours.tools.iter().map(|tool| hash(tool)).collect();
        let expected: Vec<String> = row["tools"].as_array().unwrap().iter().map(text).collect();
        assert_eq!(tools, expected, "{context} tools");
        let mut messages = ours.messages.clone();
        if let Some(first) = messages.first_mut()
            && first.role == "system"
        {
            first.content = hash(&first.content);
        }
        let wanted: Vec<Message> = serde_json::from_value(row["messages"].clone()).unwrap();
        assert_eq!(messages, wanted, "{context} messages");
        assert_eq!(
            ours.stable_message_count as i64,
            row["stable"].as_i64().unwrap(),
            "{context} stable"
        );
        checked += 1;
    }
    assert!(checked > 200, "{checked}");
}

#[test]
fn sections_follow_the_system_prompt_except_in_debug() {
    let conversation = ConversationFile::default();
    let compiler = DefaultCompiler {
        today: String::new(),
        sections: Sections {
            shared_rules: " rules ".into(),
            skills: "".into(),
            custom: " custom ".into(),
        },
    };
    let agent = compiler
        .compile(&conversation, AgentMode::Agent, "", "m")
        .unwrap();
    assert!(agent.messages[0].content.ends_with("\n\nrules\n\ncustom"));
    let debug = compiler
        .compile(&conversation, AgentMode::Debug, "", "m")
        .unwrap();
    assert!(debug.messages[0].content.ends_with("\n\ncustom"));
    assert!(!debug.messages[0].content.contains("rules"));
}
