//! What a delegated worker settles before a model call, against Go.

mod common;

use std::collections::HashMap;

use common::{Scripted, build, fnv, project, text};
use cursor_backend::delegated_compaction::Stats;
use cursor_backend::delegated_pass::{
    Identity, changed_files, compact_before_pass, overflow_window_ratio, stable_message_count,
};
use serde_json::{Value, json};

fn stats_json(stats: &Stats) -> Value {
    json!({
        "snip": stats.snipped,
        "dropped": stats.dropped,
        "before": stats.before_tokens,
        "after": stats.after_tokens,
        "bg": stats.before_groups,
        "ag": stats.after_groups,
    })
}

#[test]
fn delegated_pass_matches_go() {
    let mut scenarios: HashMap<String, Value> = HashMap::new();
    for line in include_str!("golden/delegated_compaction.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["op"] == "estimate" {
            scenarios.insert(text(&row["name"]).to_string(), row["specs"].clone());
        }
    }
    let rows: Vec<Value> = include_str!("golden/delegated_pass.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for row in &rows {
        if row["op"] == "scenario" {
            scenarios.insert(text(&row["name"]).to_string(), row["specs"].clone());
        }
    }
    let tools: Vec<String> = rows
        .iter()
        .find(|row| row["op"] == "tools")
        .map(|row| {
            row["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| text(t).to_string())
                .collect()
        })
        .unwrap();
    let mut passes = 0;
    for row in &rows {
        match text(&row["op"]) {
            "tools" | "scenario" => {}
            "ratio" => assert_eq!(
                overflow_window_ratio(row["retry"].as_u64().unwrap() as usize),
                row["out"].as_f64().unwrap(),
                "{row}"
            ),
            "changed" => {
                let want: Vec<String> = row["out"]
                    .as_array()
                    .map(|list| list.iter().map(|v| text(v).to_string()).collect())
                    .unwrap_or_default();
                assert_eq!(
                    changed_files(text(&row["tool"]), text(&row["args"])),
                    want,
                    "{row}"
                );
            }
            "identity" => {
                let id = Identity::new(text(&row["id"]), row["seq"].as_u64().unwrap());
                assert_eq!(id.task_id, text(&row["task"]), "{row}");
                assert_eq!(id.request_id, text(&row["request"]), "{row}");
                assert_eq!(id.conversation_id, text(&row["conversation"]), "{row}");
                assert_eq!(id.run_id, text(&row["run"]), "{row}");
                for (key, pass) in [("meta0", 0), ("meta3", 3)] {
                    let got: serde_json::Map<String, Value> = id
                        .metadata(pass)
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), Value::String(v)))
                        .collect();
                    assert_eq!(Value::Object(got), row[key], "{row}");
                }
            }
            "stable" => {
                let base = build(&scenarios[text(&row["name"])]);
                let n = base.len();
                let sent = match text(&row["variant"]) {
                    "same" => base.clone(),
                    "last_changed" => {
                        let mut m = base.clone();
                        m[n - 1].content.push('!');
                        m
                    }
                    "middle_changed" => {
                        let mut m = base.clone();
                        m[n / 2].content.push('?');
                        m
                    }
                    "tail" => base[2..].to_vec(),
                    "head1" => base[..1].to_vec(),
                    "extra" => {
                        let mut m = base.clone();
                        m.push(cursor_backend::model::types::Message {
                            role: "user".to_string(),
                            content: "more".to_string(),
                            ..Default::default()
                        });
                        m
                    }
                    other => panic!("variant {other}"),
                };
                assert_eq!(
                    stable_message_count(row["stable"].as_u64().unwrap() as usize, &base, &sent)
                        as u64,
                    row["out"].as_u64().unwrap(),
                    "{row}"
                );
            }
            "stable_empty" => {
                let plain = build(&scenarios["plain"]);
                assert_eq!(
                    stable_message_count(3, &[], &plain) as u64,
                    row["a"].as_u64().unwrap()
                );
                assert_eq!(
                    stable_message_count(3, &plain, &[]) as u64,
                    row["b"].as_u64().unwrap()
                );
            }
            "pass" => {
                passes += 1;
                let history = build(&scenarios[text(&row["name"])]);
                let window = row["window"].as_i64().unwrap();
                let window = (window >= 0).then_some(window as u32);
                let script = if row["script"] == 1 {
                    vec![json!({"err": "boom"}), json!({"err": "again"})]
                } else {
                    vec![]
                };
                let mut provider = Scripted {
                    script,
                    calls: vec![],
                    used: 0,
                };
                let tool_set: &[String] = if row["tools"] == 1 { &tools } else { &[] };
                let result = compact_before_pass(
                    &mut provider,
                    " task-1 ",
                    window,
                    &history,
                    tool_set,
                    row["ratio"].as_f64().unwrap(),
                    row["prev"].as_i64().unwrap(),
                );
                assert_eq!(
                    provider.calls.len() as u64,
                    row["calls"].as_u64().unwrap(),
                    "{row}"
                );
                match result {
                    Ok(view) => {
                        assert!(row["err"].is_null(), "{row}");
                        assert_eq!(project(&view.messages), row["messages"], "{row}");
                        assert_eq!(
                            view.history_messages.len() as u64,
                            row["history_len"].as_u64().unwrap(),
                            "{row}"
                        );
                        assert_eq!(stats_json(&view.stats), row["stats"], "{row}");
                        assert_eq!(view.budget_tokens, row["budget"].as_i64().unwrap(), "{row}");
                        assert_eq!(view.input_tokens, row["input"].as_i64().unwrap(), "{row}");
                        assert_eq!(
                            view.previous_sent_input_tokens,
                            row["prev_out"].as_i64().unwrap(),
                            "{row}"
                        );
                    }
                    Err(message) => assert_eq!(message, text(&row["err"]), "{row}"),
                }
            }
            other => panic!("unknown op {other}"),
        }
    }
    assert!(passes > 800, "only {passes} pass rows");
    let _ = fnv("");
}
