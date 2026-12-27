//! Replays recorded supervisor outputs and compares the decision with Go.

use cursor_backend::supervisor_decision::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// Go and serde word a syntax error differently; everything else is the same.
fn same_error(got: &str, want: &str) -> bool {
    if got == want {
        return true;
    }
    let syntax = |text: &str| {
        let rest = text
            .strip_prefix("decode supervisor decision: ")
            .filter(|rest| !rest.starts_with("json:"));
        if let Some(rest) = rest {
            return Some(rest.is_empty());
        }
        None
    };
    if syntax(want).is_some() {
        return got.starts_with("decode supervisor decision: ") && !got.contains("json:");
    }
    let trailing = "supervisor returned trailing JSON content: ";
    want.starts_with(trailing) && got.starts_with(trailing)
}

#[test]
fn matches_go() {
    let text = include_str!("golden/supervisor_decision.jsonl");
    let (mut rows, mut ok) = (0, 0);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let allowed: Vec<String> = row["allowed"]
            .as_array()
            .into_iter()
            .flatten()
            .map(s)
            .collect();
        let got = decode(&s(&row["raw"]), &allowed);
        match (got, row.get("err")) {
            (Err(got), Some(want)) => {
                assert!(same_error(&got, &s(want)), "{line}\n{got}");
            }
            (Ok(got), None) => {
                ok += 1;
                assert_eq!(got.kind, s(&row["kind"]), "{line}");
                assert_eq!(got.reason, s(&row["reason"]), "{line}");
                assert_eq!(got.summary, s(&row["summary"]), "{line}");
            }
            (got, want) => panic!("{line}\n{got:?} vs {want:?}"),
        }
    }
    assert!(rows > 4000 && ok > 100, "{rows} rows, {ok} decisions");
}

#[test]
fn the_wording_of_each_refusal() {
    let allowed = vec!["accept".to_string()];
    assert_eq!(
        decode(r#"{"kind":"retry","reason":"r"}"#, &allowed).unwrap_err(),
        "supervisor decision kind \"retry\" is not allowed"
    );
    assert!(action_allowed("x", &[]));
    assert!(!action_allowed("", &[]));
}

#[test]
fn the_size_limit_is_inclusive() {
    let head = r#"{"kind":"accept","reason":""#;
    let pad = |total: usize| format!("{head}{}\"}}", "z".repeat(total - head.len() - 2));
    assert!(decode(&pad(MAX_DECISION_BYTES), &[]).is_ok());
    assert_eq!(
        decode(&pad(MAX_DECISION_BYTES + 1), &[]).unwrap_err(),
        "supervisor decision exceeded 16384 bytes"
    );
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

#[test]
fn prompts_match_go() {
    let text = include_str!("golden/supervisor_prompts.jsonl");
    let (mut reviews, mut bounded) = (0, 0);
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if s(&row["kind"]) == "bounded" {
            bounded += 1;
            assert_eq!(bounded_error(&s(&row["msg"])), s(&row["out"]), "{line}");
            continue;
        }
        reviews += 1;
        let allowed = strings(&row["allowed"]);
        assert_eq!(system_prompt(&allowed), s(&row["system"]), "{line}");
        let issue = row["issue"]
            .as_array()
            .map(|pair| (s(&pair[0]), s(&pair[1])));
        let input = ReviewInput {
            aggregate_id: s(&row["agg"]),
            task_id: s(&row["task"]),
            parent_exec_id: s(&row["parent"]),
            provider_pass: row["pass"].as_i64().unwrap(),
            model_name: s(&row["model_name"]),
            model_id: s(&row["model_id"]),
            model_group_id: s(&row["group"]),
            status: s(&row["status"]),
            round: row["round"].as_i64().unwrap(),
            goal: s(&row["goal"]),
            scope: s(&row["scope"]),
            role: s(&row["role"]),
            expected_output: s(&row["expected"]),
            done_criteria: strings(&row["done"]),
            phase: s(&row["phase"]),
            progress_summary: s(&row["progress"]),
            blocker: s(&row["blocker"]),
            recent_tool_names: strings(&row["tools"]),
            changed_files: strings(&row["files"]),
            issue,
            output: s(&row["output"]),
            error: s(&row["error"]),
            allowed,
        };
        assert_eq!(review_prompt(&input), s(&row["prompt"]), "{line}");
    }
    assert_eq!((reviews, bounded), (400, 150));
}
