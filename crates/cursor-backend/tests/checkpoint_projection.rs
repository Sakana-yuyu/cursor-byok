//! The checkpoint projected from a JSON history, byte for byte as Go projects
//! it (`projector.go` `ProjectCheckpointProjection`).

use std::collections::BTreeMap;

use base64::Engine as _;
use cursor_backend::checkpoint_projection::{self, CheckpointProjection};
use cursor_backend::history::{ConversationFile, HistoryEntry, Timestamp};
use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use serde_json::Value;
use serde_json::value::RawValue;

fn at(second: i64) -> Timestamp {
    Timestamp(time::OffsetDateTime::from_unix_timestamp(1_700_000_000 + second).unwrap())
}

fn raw(payload: String) -> Option<Box<RawValue>> {
    Some(RawValue::from_string(payload).unwrap())
}

fn entry(
    seq: i64,
    turn: i64,
    request: &str,
    role: &str,
    kind: &str,
    payload: String,
) -> HistoryEntry {
    HistoryEntry {
        seq,
        turn_seq: turn,
        request_id: request.into(),
        role: role.into(),
        kind: kind.into(),
        payload: raw(payload),
        created_at: at(seq),
        ..HistoryEntry::default()
    }
}

fn user(seq: i64, turn: i64, request: &str, text: &str) -> HistoryEntry {
    let message = agent::UserMessage {
        text: text.into(),
        ..Default::default()
    };
    let payload = cursor_proto::to_json(&message).unwrap().to_string();
    entry(seq, turn, request, "user", "user_message", payload)
}

fn assistant(seq: i64, turn: i64, request: &str, text: &str, reasoning: &str) -> HistoryEntry {
    let payload = if reasoning.is_empty() {
        serde_json::json!({"text": text})
    } else {
        serde_json::json!({"text": text, "reasoning_content": reasoning})
    };
    entry(
        seq,
        turn,
        request,
        "assistant",
        "assistant_text",
        payload.to_string(),
    )
}

fn metadata(seq: i64, turn: i64, request: &str, kind: &str, value: Value) -> HistoryEntry {
    entry(
        seq,
        turn,
        request,
        "system",
        "metadata",
        serde_json::json!({"type": kind, "value": value}).to_string(),
    )
}

fn compaction(seq: i64, turn: i64, request: &str, summary: &str) -> HistoryEntry {
    entry(
        seq,
        turn,
        request,
        "system",
        "compaction_summary",
        serde_json::json!({"summary": summary}).to_string(),
    )
}

fn runtime_state(seq: i64, turn: i64, request: &str) -> HistoryEntry {
    entry(
        seq,
        turn,
        request,
        "system",
        "runtime_state",
        serde_json::json!({
            "plan_text": "ship it",
            "plans": {"current": {"id": "current", "path": "plans/a.md"}},
            "todos": [{"id": "t1", "content": "do", "status": 1, "created_at": 5, "updated_at": 6}],
        })
        .to_string(),
    )
}

// The spread is not needless: prost messages grow fields the test does not set.
#[allow(clippy::needless_update)]
fn write_call() -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::EditToolCall(agent::EditToolCall {
            args: Some(agent::EditArgs {
                path: "a.txt".into(),
                stream_content: Some("hello".into()),
                ..Default::default()
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

fn shell_call() -> agent::ToolCall {
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::ShellToolCall(
            agent::ShellToolCall {
                args: Some(agent::ShellArgs {
                    command: "echo hi".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
        ..Default::default()
    }
}

fn tool_entry(
    seq: i64,
    turn: i64,
    request: &str,
    kind: &str,
    id: &str,
    name: &str,
    call: agent::ToolCall,
) -> HistoryEntry {
    let role = if kind == "tool_result" {
        "tool"
    } else {
        "assistant"
    };
    entry(
        seq,
        turn,
        request,
        role,
        kind,
        serde_json::json!({
            "tool_call_id": id,
            "tool_name": name,
            "tool_call": cursor_proto::to_json(&call).unwrap(),
        })
        .to_string(),
    )
}

fn conversation(id: &str, next_turn: i64, entries: Vec<HistoryEntry>) -> ConversationFile {
    ConversationFile {
        schema_version: 1,
        conversation_id: id.into(),
        root_conversation_id: id.into(),
        mode: "agent".into(),
        token_details_used_tokens: 7,
        token_details_max_tokens: 1000,
        created_at: at(0),
        updated_at: at(0),
        next_turn_seq: next_turn,
        next_entry_seq: entries.len() as i64 + 1,
        entries,
        current_plans: BTreeMap::new(),
        ..ConversationFile::default()
    }
}

fn scenario(name: &str) -> ConversationFile {
    match name {
        "empty" => conversation("conv-empty", 1, Vec::new()),
        "simple_turn" => conversation(
            "conv-simple",
            2,
            vec![
                user(1, 1, "r1", "hi"),
                assistant(2, 1, "r1", "hello", ""),
                metadata(
                    3,
                    1,
                    "r1",
                    "turn_completed",
                    serde_json::json!({"model_call_id":"m1"}),
                ),
            ],
        ),
        "reasoning_two_turns" => conversation(
            "conv-two",
            3,
            vec![
                user(1, 1, "r1", "first"),
                assistant(2, 1, "r1", "answer one", "think one"),
                user(3, 2, "r2", "second"),
                assistant(4, 2, "r2", "answer two", "think two"),
            ],
        ),
        "summaries" => conversation(
            "conv-summary",
            3,
            vec![
                user(1, 1, "r1", "before"),
                compaction(2, 1, "r1", "first summary"),
                user(3, 2, "r2", "after"),
                compaction(4, 2, "r2", "second summary"),
            ],
        ),
        "turn_edge_cases" => conversation(
            "conv-edge",
            3,
            vec![
                user(1, 1, "r1", "first"),
                user(2, 2, "r2", "other turn"),
                assistant(
                    3,
                    1,
                    "r1",
                    "[canvas](C:/x/.cursor/projects/p/canvases/foo.canvas.tsx)",
                    "  think  ",
                ),
                user(4, 1, "r1", "second user"),
            ],
        ),
        "persistent_tools" => conversation(
            "conv-tools",
            2,
            vec![
                user(1, 1, "r1", "use tools"),
                tool_entry(2, 1, "r1", "tool_call", "s1", "Shell", shell_call()),
                tool_entry(3, 1, "r1", "tool_result", "s1", "Shell", shell_call()),
                tool_entry(4, 1, "r1", "tool_call", "w1", "Write", write_call()),
                tool_entry(5, 1, "r1", "tool_result", "w1", "Write", write_call()),
            ],
        ),
        "runtime_state" => conversation(
            "conv-runtime",
            2,
            vec![user(1, 1, "r1", "state"), runtime_state(2, 1, "r1")],
        ),
        "imported_turns" => {
            let mut conversation =
                conversation("conv-imported", 2, vec![user(1, 1, "r1", "local")]);
            conversation.imported_turn_ids = vec![vec![1, 2, 3], vec![4, 5]];
            conversation
        }
        other => panic!("unknown scenario {other}"),
    }
}

fn bytes(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

fn hex_bytes(text: &str) -> Vec<u8> {
    hex::decode(text).unwrap()
}

fn assert_same(projection: &CheckpointProjection, row: &Value) {
    assert_eq!(
        projection.state.encode_to_vec(),
        bytes(row["state"].as_str().unwrap()),
        "{} state",
        row["name"]
    );
    let blobs = row["blobs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    assert_eq!(
        projection.blobs.len(),
        blobs.len(),
        "{} blob count",
        row["name"]
    );
    for (got, expected) in projection.blobs.iter().zip(blobs) {
        assert_eq!(
            got.id,
            hex_bytes(expected["id"].as_str().unwrap()),
            "{} blob id",
            row["name"]
        );
        assert_eq!(
            got.data,
            bytes(expected["data"].as_str().unwrap()),
            "{} blob data",
            row["name"]
        );
    }
}

#[test]
fn checkpoint_projection_matches_go_bytes() {
    let mut rows = 0;
    for line in include_str!("golden/checkpoint_projection.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let name = row["name"].as_str().unwrap();
        let projection =
            checkpoint_projection::project(&scenario(name), "Wednesday Nov 15, 2023").unwrap();
        assert_same(&projection, &row);
    }
    assert_eq!(rows, 8);
}
