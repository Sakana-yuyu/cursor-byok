//! The assistant messages for calls still waiting, against what Go built.

use std::time::{Duration, SystemTime};

use cursor_backend::pending::tool_for_interaction;
use cursor_backend::pending_calls::{
    PendingCall, build, exec_sort_key, interaction_sort_key, tool_for_exec_kind,
};
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn opened(row: &Value) -> Option<SystemTime> {
    if row["zero"] == true {
        return None;
    }
    let nanos = row["opened"].as_i64().unwrap();
    Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos as u64))
}

#[test]
fn pending_calls_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/pending_calls.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if let Some(kind) = row.get("execKind") {
            assert_eq!(tool_for_exec_kind(text(kind)), text(&row["tool"]), "{row}");
            continue;
        }
        if let Some(kind) = row.get("interactionKind") {
            assert_eq!(
                tool_for_interaction(text(kind)),
                text(&row["tool"]),
                "{row}"
            );
            continue;
        }
        let mut calls = Vec::new();
        for exec in row["execs"].as_array().into_iter().flatten() {
            let name = tool_for_exec_kind(text(&exec["kind"]));
            calls.push((
                exec_sort_key(exec["message"].as_u64().unwrap() as u32),
                PendingCall {
                    opened_at: opened(exec),
                    tool_call_id: text(&exec["call"]),
                    tool_name: name,
                    arguments: text(&exec["args"]),
                    reasoning: text(&exec["reasoning"]),
                    signature: text(&exec["signature"]),
                },
            ));
        }
        for inter in row["interactions"].as_array().into_iter().flatten() {
            let name = tool_for_interaction(text(&inter["kind"]));
            calls.push((
                interaction_sort_key(text(&inter["id"])),
                PendingCall {
                    opened_at: opened(inter),
                    tool_call_id: text(&inter["call"]),
                    tool_name: name,
                    arguments: text(&inter["args"]),
                    reasoning: text(&inter["reasoning"]),
                    signature: text(&inter["signature"]),
                },
            ));
        }
        let expected: Vec<&str> = row["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        assert_eq!(build(&calls), expected, "{row}");
    }
    assert_eq!(rows, 437);
}

fn one(tool_name: &str, arguments: &str) -> String {
    let call = PendingCall {
        tool_call_id: "c",
        tool_name,
        arguments,
        ..PendingCall::default()
    };
    build(&[(String::new(), call)]).remove(0)
}

#[test]
fn sort_keys_are_padded_to_twenty_digits() {
    assert_eq!(exec_sort_key(5), "exec-00000000000000000005");
    assert_eq!(interaction_sort_key(" 7 "), "interaction-7");
}

#[test]
fn the_tool_name_is_trimmed() {
    assert!(one(" Shell ", "").contains(r#""toolName":"Shell""#));
}

#[test]
fn arguments_lose_only_the_space_between_tokens() {
    let args = "{ \"a\" :\t\"p\\\" q\" ,\r\n\"b\":\"x\\\\\" , \"c\":\"\u{2029}<>&\" }";
    assert!(
        one("T", args).contains(r#""args":{"a":"p\" q","b":"x\\","c":"\u2029\u003c\u003e\u0026"}"#),
        "{}",
        one("T", args)
    );
}
