//! Replays the recorded stream messages and checkpoints against Go.

use cursor_backend::events::*;
use cursor_proto::agent::v1 as agent;
use prost::Message;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 14695981039346656037;
    for &c in bytes {
        h ^= u64::from(c);
        h = h.wrapping_mul(1099511628211);
    }
    hex(&h.to_be_bytes())
}

fn state(text: &str) -> agent::ConversationStateStructure {
    agent::ConversationStateStructure::decode(unhex(text).as_slice()).unwrap()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/events.jsonl");
    let (mut msgs, mut trims, mut checkpoints, mut bigs, mut shells, mut edges) =
        (0, 0, 0, 0, 0, 0);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        match s(&row["kind"]).as_str() {
            "msg" => {
                msgs += 1;
                let a = &row["args"];
                let text0 = || s(&a[0]);
                let got = match s(&row["name"]).as_str() {
                    "text" => text_delta(&text0()),
                    "summary" => summary(&text0()),
                    "summary_completed" => summary_completed(&text0()),
                    "task_thinking" => {
                        task_tool_call_delta("c", "m", thinking_delta_interaction(&text0(), 1))
                    }
                    "task_text" => task_tool_call_delta("c", "m", text_delta_interaction(&text0())),
                    "thinking" => thinking_delta(&text0(), a[1].as_i64().unwrap() as i32),
                    "partial" => partial_tool_call(
                        "call",
                        "model",
                        Some(agent::ToolCall::default()),
                        &text0(),
                    ),
                    "shell_stdout" => shell_output_delta(agent::ShellOutputDeltaUpdate {
                        event: Some(agent::shell_output_delta_update::Event::Stdout(
                            agent::ShellStreamStdout { data: text0() },
                        )),
                    }),
                    "heartbeat" => heartbeat(),
                    "summary_started" => summary_started(),
                    "thinking_completed" => thinking_completed(a[0].as_i64().unwrap() as i32),
                    "turn_ended" => turn_ended(
                        a[0].as_i64().unwrap(),
                        a[1].as_i64().unwrap(),
                        a[2].as_i64().unwrap(),
                        a[3].as_i64().unwrap(),
                    ),
                    "abort" => exec_abort(a[0].as_u64().unwrap() as u32),
                    "blob" => {
                        let id = a[0].as_u64().unwrap() as u32;
                        set_checkpoint_blob(id, &[1, 2, id as u8], b"data")
                    }
                    "started" => tool_call_started("a", "b", Some(Default::default())),
                    "completed" => tool_call_completed("a", "b", Some(Default::default())),
                    "started_nil" => tool_call_started("", "", None),
                    other => panic!("{other}"),
                };
                assert_eq!(hex(&got.encode_to_vec()), s(&row["hex"]), "{line}");
            }
            "shell" => {
                shells += 1;
                use agent::shell_output_delta_update::Event;
                let data = s(&row["text"]);
                let event = match s(&row["which"]).as_str() {
                    "out" => Some(Event::Stdout(agent::ShellStreamStdout { data })),
                    "err" => Some(Event::Stderr(agent::ShellStreamStderr { data })),
                    _ => None,
                };
                let got = shell_tool_call_delta("c", "m", &agent::ShellOutputDeltaUpdate { event });
                match (got, row["hex"].as_str()) {
                    (None, None) => {}
                    (Some(got), Some(want)) => assert_eq!(hex(&got.encode_to_vec()), want),
                    (got, want) => panic!("{got:?} vs {want:?}"),
                }
            }
            "trim" => {
                trims += 1;
                let mut st = state(&s(&row["in"]));
                trim_checkpoint_for_wire(&mut st, row["max"].as_i64().unwrap().max(0) as usize);
                let out = st.encode_to_vec();
                assert_eq!(out.len() as u64, row["out_len"].as_u64().unwrap(), "{line}");
                // Map entries come out in any order, so compare what they say.
                assert_eq!(st, state(&s(&row["out"])), "{line}");
            }
            "checkpoint" => {
                checkpoints += 1;
                let input = s(&row["in"]);
                let st = (!input.is_empty()).then(|| state(&input));
                let want = agent::AgentServerMessage::decode(unhex(&s(&row["out"])).as_slice());
                assert_eq!(checkpoint(st.as_ref()), want.unwrap());
            }
            "edge" => {
                edges += 1;
                let st = agent::ConversationStateStructure {
                    turns: vec![vec![b't'; row["n"].as_u64().unwrap() as usize]],
                    plan: Some(b"pl".to_vec()),
                    token_details: Some(agent::ConversationTokenDetails {
                        max_tokens: 5,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                assert_eq!(st.encoded_len() as u64, row["in_len"].as_u64().unwrap());
                let out = checkpoint(Some(&st)).encode_to_vec();
                assert_eq!(out.len() as u64, row["out_len"].as_u64().unwrap(), "{line}");
                assert_eq!(fnv(&out), s(&row["out_hash"]), "{line}");
            }
            "checkpoint_big" => {
                bigs += 1;
                let i = row["seed"].as_u64().unwrap();
                let fixed = |n: usize, size: usize| -> Vec<Vec<u8>> {
                    (0..n).map(|k| vec![b'a' + (k % 26) as u8; size]).collect()
                };
                let mut st = agent::ConversationStateStructure {
                    root_prompt_messages_json: fixed(200, 6000),
                    turns: fixed(100, 8000),
                    plan: Some(b"keep".to_vec()),
                    token_details: Some(agent::ConversationTokenDetails {
                        used_tokens: 9,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if i % 2 == 1 {
                    st.summary = Some(vec![b'S'; 600 * 1024]);
                    st.todos = vec![b"td".to_vec()];
                }
                assert_eq!(st.encoded_len() as u64, row["in_len"].as_u64().unwrap());
                assert_eq!(fnv(&st.encode_to_vec()), s(&row["in_hash"]));
                let out = checkpoint(Some(&st)).encode_to_vec();
                assert_eq!(out.len() as u64, row["out_len"].as_u64().unwrap(), "{line}");
                assert_eq!(fnv(&out), s(&row["out_hash"]), "{line}");
            }
            other => panic!("{other}"),
        }
    }
    assert!(msgs > 60 && shells > 10, "{msgs} {shells}");
    assert_eq!((trims, checkpoints, bigs, edges), (600, 81, 6, 4));
}
