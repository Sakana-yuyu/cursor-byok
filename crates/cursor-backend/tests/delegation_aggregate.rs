//! Checks the batch result and the finished Task card against what the Go
//! service produced for the same inputs.

use base64::Engine;
use cursor_backend::delegation_aggregate::*;
use prost::Message;
use serde_json::Value;

fn golden() -> Vec<Value> {
    include_str!("golden/delegation_aggregate.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

#[test]
fn finished_cards_match_go() {
    let mut count = 0;
    for row in golden().iter().filter(|r| r["kind"] == "call") {
        let call = completed_task_call(
            text(row, "args"),
            text(row, "payload"),
            text(row, "agent"),
            row["dur"].as_u64().unwrap(),
        );
        let want = base64::engine::general_purpose::STANDARD
            .decode(text(row, "out"))
            .unwrap();
        assert_eq!(call.encode_to_vec(), want, "{row}");
        count += 1;
    }
    assert!(count > 100);
}

#[test]
fn rewritten_model_matches_go() {
    for row in golden().iter().filter(|r| r["kind"] == "rewrite") {
        assert_eq!(
            rewrite_worker_model(text(row, "args"), text(row, "model")),
            text(row, "out"),
            "{row}"
        );
    }
}

#[test]
fn concurrency_matches_go() {
    for row in golden().iter().filter(|r| r["kind"] == "conc") {
        assert_eq!(
            normalized_concurrency(row["in"].as_i64().unwrap()),
            row["out"].as_u64().unwrap() as usize
        );
    }
}

#[test]
fn model_choice_matches_go() {
    let mut count = 0;
    for row in golden().iter().filter(|r| r["kind"] == "selected") {
        let selected: Vec<String> = row["sel"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
            .unwrap_or_default();
        let details: Vec<ModelDetail> = row["dets"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| ModelDetail {
                        model_id: d["M"].as_str().unwrap().into(),
                        display_model_id: d["D"].as_str().unwrap().into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            model_selected(&selected, &details, text(row, "q")),
            row["out"].as_bool().unwrap(),
            "{row}"
        );
        count += 1;
    }
    assert_eq!(count, 400);
}

#[test]
fn a_result_reads_back_as_go_wrote_it() {
    for row in golden().iter().filter(|r| r["kind"] == "marshal") {
        let payload = text(row, "out");
        assert_eq!(AggregateResult::from_json(payload).to_json(), payload);
    }
}

fn snapshot(id: &str, status: &str, output: &str, error: &str) -> Option<WorkerSnapshot> {
    Some(WorkerSnapshot {
        id: id.into(),
        status: status.into(),
        output: output.into(),
        error: error.into(),
        ..Default::default()
    })
}

#[test]
fn a_batch_where_everything_finished_is_completed() {
    let result = collect(
        "ag",
        &[
            snapshot("a", "completed", "x", ""),
            snapshot("b", "completed", "y", ""),
        ],
        vec![],
    );
    assert_eq!((result.status.as_str(), result.succeeded), ("completed", 2));
    assert_eq!(result.error, "");
}

#[test]
fn an_empty_batch_counts_as_completed() {
    let result = collect("ag", &[], vec![]);
    assert_eq!(result.status, "completed");
    assert_eq!(
        result.to_json(),
        r#"{"aggregate_id":"ag","status":"completed","succeeded":0,"failed":0,"canceled":0,"tasks":null}"#
    );
}

#[test]
fn a_mixed_batch_is_partial_and_lifts_the_first_error() {
    let result = collect(
        "ag",
        &[
            snapshot("a", "completed", "x", ""),
            snapshot("b", "failed", "", "  "),
            snapshot("c", "failed", "", " disk full "),
        ],
        vec![],
    );
    assert_eq!(result.status, "partial_success");
    assert_eq!(
        (result.succeeded, result.failed, result.canceled),
        (1, 2, 0)
    );
    assert_eq!(result.error, "disk full");
}

#[test]
fn canceled_and_timed_out_workers_count_as_canceled() {
    let result = collect(
        "ag",
        &[
            snapshot("a", "canceled", "", ""),
            snapshot("b", "timed_out", "", ""),
        ],
        vec![],
    );
    assert_eq!(result.status, "canceled");
    assert_eq!(result.canceled, 2);
    // A cancellation alone is not a failure, so no fallback text.
    assert_eq!(result.error, "");
}

#[test]
fn failures_without_any_text_get_a_fallback() {
    let result = collect(
        "ag",
        &[
            snapshot("a", "failed", "", ""),
            snapshot("b", "canceled", "", ""),
        ],
        vec![],
    );
    assert_eq!(result.status, "failed");
    assert_eq!(
        result.error,
        "委派 worker 失败（1 个），但未捕获到具体错误文本"
    );
}

#[test]
fn submission_errors_come_first_and_count() {
    let rejected = WorkerResult {
        task_id: "r".into(),
        status: "failed".into(),
        error: "queue full".into(),
        ..Default::default()
    };
    let result = collect("ag", &[snapshot("a", "completed", "x", "")], vec![rejected]);
    assert_eq!(result.tasks[0].task_id, "r");
    assert_eq!(result.tasks[1].task_id, "a");
    assert_eq!(
        (result.status.as_str(), result.error.as_str()),
        ("partial_success", "queue full")
    );
}

#[test]
fn a_worker_the_scheduler_forgot_is_skipped_but_still_shares_the_budget() {
    let big = "x".repeat(40 * 1024);
    // Two workers share 48 KiB, so each may keep 24 KiB even though one is gone.
    let result = collect("ag", &[snapshot("a", "completed", &big, ""), None], vec![]);
    assert_eq!(result.tasks.len(), 1);
    assert!(result.tasks[0].output.len() <= 24 * 1024);
    assert!(
        result.tasks[0]
            .output
            .contains("[truncated: Task result exceeded 24576 bytes")
    );
}

#[test]
fn output_is_dropped_when_the_share_is_tiny() {
    // 48 KiB / 400 workers is under 128 bytes each.
    let snapshots: Vec<_> = (0..400)
        .map(|i| snapshot(&format!("t{i}"), "completed", "result", ""))
        .collect();
    let result = collect("ag", &snapshots, vec![]);
    assert!(result.tasks.iter().all(|t| t.output.is_empty()));
    // 48 KiB / 384 workers is exactly 128 bytes, so the output stays.
    let snapshots: Vec<_> = (0..384)
        .map(|i| snapshot(&format!("t{i}"), "completed", "result", ""))
        .collect();
    let result = collect("ag", &snapshots, vec![]);
    assert!(result.tasks.iter().all(|t| t.output == "result"));
}

#[test]
fn errors_are_cut_to_two_kib() {
    let long = "e".repeat(5000);
    let result = collect("ag", &[snapshot("a", "failed", "", &long)], vec![]);
    assert!(result.tasks[0].error.len() <= 2048);
    assert!(
        result.tasks[0]
            .error
            .contains("[truncated: Task error result exceeded 2048 bytes")
    );
}

#[test]
fn the_card_steps_name_each_worker() {
    let tasks = vec![
        WorkerResult {
            task_id: "t1".into(),
            model_id: "gpt".into(),
            status: "completed".into(),
            output: " done ".into(),
            ..Default::default()
        },
        WorkerResult {
            task_id: "t2".into(),
            model_group_id: "g".into(),
            error: "bad".into(),
            ..Default::default()
        },
    ];
    let steps = conversation_steps(&tasks);
    let texts: Vec<String> = steps
        .iter()
        .map(|s| match s.message.as_ref().unwrap() {
            cursor_proto::agent::v1::conversation_step::Message::AssistantMessage(m) => {
                m.text.clone()
            }
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(texts, ["[completed] gpt\ndone", "[unknown] g\n错误：bad"]);
    assert_eq!(conversation_steps(&[]).len(), 1);
}

#[test]
fn durations_need_both_ends() {
    use std::time::Duration;
    use tokio::time::Instant;
    let start = Instant::now();
    let end = start + Duration::from_millis(1500);
    assert_eq!(duration_ms(Some(start), Some(end)), 1500);
    assert_eq!(duration_ms(Some(start), None), 0);
    assert_eq!(duration_ms(None, Some(end)), 0);
    assert_eq!(duration_ms(Some(end), Some(start)), 0);
}

#[test]
fn the_subagent_identity_follows_the_parent_call() {
    assert_eq!(subagent_id(" tc1 "), "local-delegation:tc1");
    assert_eq!(subagent_id("  "), "local-delegation:unknown");
}

#[test]
fn negative_counts_are_kept_not_dropped() {
    let payload = r#"{"aggregate_id":"a","status":"failed","succeeded":0,"failed":0,"canceled":0,"tasks":[{"task_id":"t","model_id":"","model_group_id":"","execution_mode":"","status":"failed","duration_ms":0,"tool_call_count":0,"retry_count":-1}]}"#;
    assert_eq!(AggregateResult::from_json(payload).to_json(), payload);
}
