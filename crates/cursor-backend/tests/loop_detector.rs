//! Replays recorded loop-detector runs and compares them with Go.

use std::collections::BTreeMap;
use std::time::Duration;

use cursor_backend::history::Timestamp;
use cursor_backend::loop_detector::*;
use serde_json::Value;
use time::OffsetDateTime;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().map(s).collect())
        .unwrap_or_default()
}

fn at(value: &Value) -> Option<OffsetDateTime> {
    let stamp: Timestamp = serde_json::from_value(value.clone()).unwrap();
    (!stamp.is_zero()).then_some(stamp.0)
}

fn metadata(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .map(|map| map.iter().map(|(k, v)| (k.clone(), s(v))).collect())
        .unwrap_or_default()
}

fn checkpoint(value: &Value) -> Checkpoint {
    Checkpoint {
        aggregate_id: s(&value["AggregateID"]),
        task_id: s(&value["TaskID"]),
        round: value["Round"].as_i64().unwrap(),
        phase: s(&value["Phase"]),
        step: value["Step"].as_i64().unwrap(),
        recent_tool_names: list(&value["RecentToolNames"]),
        changed_file_summaries: list(&value["ChangedFileSummaries"]),
        progress_summary: s(&value["ProgressSummary"]),
        blocker: s(&value["Blocker"]),
        effective_progress_at: at(&value["EffectiveProgressAt"]),
        event_sequence: value["EventSequence"].as_u64().unwrap_or(0),
    }
}

#[test]
fn matches_go() {
    let (mut rows, mut issues) = (0, 0);
    for line in include_str!("golden/loop_detector.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let input = &row["in"];
        let contract = (!input["Contract"].is_null()).then(|| {
            let contract = &input["Contract"];
            Contract {
                scope: s(&contract["Scope"]),
                expected_output: s(&contract["ExpectedOutput"]),
                done_criteria: list(&contract["DoneCriteria"]),
                checkpoint_interval: Duration::from_nanos(
                    contract["CheckpointInterval"].as_u64().unwrap(),
                ),
                workspace_hint: s(&contract["WorkspaceHint"]),
            }
        });
        let got = detect_checkpoint_issue(Input {
            contract,
            current: checkpoint(&input["Current"]),
            previous: (!input["Previous"].is_null()).then(|| checkpoint(&input["Previous"])),
            tool_signature: s(&input["ToolSignature"]),
            recent_tool_signatures: list(&input["RecentToolSignatures"]),
            changed_files: list(&input["ChangedFiles"]),
            error_text: s(&input["ErrorText"]),
            previous_error_text: s(&input["PreviousErrorText"]),
            output_summary: s(&input["OutputSummary"]),
            previous_output_summary: s(&input["PreviousOutputSummary"]),
            result_metadata: metadata(&input["ResultMetadata"]),
            previous_result_metadata: metadata(&input["PreviousResultMetadata"]),
            claimed_completion: input["ClaimedCompletion"].as_bool().unwrap(),
            now: at(&row["now"]).unwrap(),
        });
        match (got, row.get("issue")) {
            (None, None) => {}
            (Some(got), Some(want)) => {
                issues += 1;
                assert_eq!(got.code, s(&want["code"]), "{line}");
                assert_eq!(got.summary, s(&want["summary"]), "{line}");
                assert_eq!(got.tool_signature, s(&want["sig"]), "{line}");
                assert_eq!(got.changed_files, list(&want["files"]), "{line}");
                assert_eq!(got.round, want["round"].as_i64().unwrap(), "{line}");
                assert_eq!(got.step, want["step"].as_i64().unwrap(), "{line}");
                assert_eq!(Some(got.detected_at), at(&want["at"]), "{line}");
            }
            (got, want) => panic!("{line}: {got:?} vs {want:?}"),
        }
    }
    assert_eq!(rows, 9000);
    assert!(issues > 500);
}
