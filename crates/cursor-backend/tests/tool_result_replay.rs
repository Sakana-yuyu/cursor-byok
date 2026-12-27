//! What is shown of a tool's result, against what Go's
//! `limitProjectedToolResultReplay` gave for the same results.

mod common;

use cursor_backend::tool_result_replay::limit_result;
use serde_json::Value;

fn build(spec: &Value) -> String {
    let text = |key: &str| spec[key].as_str().unwrap_or("").to_string();
    let n = spec["n"].as_u64().unwrap_or(0) as usize;
    format!("{}{}{}", text("pre"), text("unit").repeat(n), text("post"))
}

#[test]
fn shown_results_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/tool_result_replay.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let content = build(&row["content"]);
        let result = build(&row["result"]);
        let out = limit_result(
            row["tool"].as_str().unwrap(),
            &content,
            &result,
            row["stored"] == true,
            row["hist"] == true,
        );
        let describe = format!(
            "{} stored={} hist={} content-len={} result-len={}",
            row["tool"],
            row["stored"],
            row["hist"],
            content.len(),
            result.len()
        );
        assert_eq!(out.len() as u64, row["len"].as_u64().unwrap(), "{describe}");
        assert_eq!(
            common::fnv(&out),
            row["hash"].as_str().unwrap(),
            "{describe}"
        );
    }
    assert!(rows > 10_000);
}
