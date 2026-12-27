//! Checks which workers a Task fans out to against the Go service.

use std::collections::HashMap;

use cursor_backend::delegation_aggregate::ModelDetail;
use cursor_backend::delegation_workers::*;
use serde_json::Value;

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}

fn perms(value: &Value) -> HashMap<String, bool> {
    value
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn workers_match_go() {
    let mut nonempty = 0;
    let mut empty = 0;
    for line in include_str!("golden/delegation_workers.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let config = WorkerConfig {
            enabled: row["enabled"].as_bool().unwrap(),
            supervision_enabled: row["sup"].as_bool().unwrap(),
            worker_group_id: row["wg"].as_str().unwrap().into(),
            groups: row["groups"]
                .as_array()
                .map(|groups| {
                    groups
                        .iter()
                        .map(|g| ModelGroup {
                            id: g["ID"].as_str().unwrap().into(),
                            enabled: g["On"].as_bool().unwrap(),
                            model_ids: strings(&g["Ids"]),
                            execution_mode: g["Mode"].as_str().unwrap().into(),
                            tool_permissions: perms(&g["Perms"]),
                            ..Default::default()
                        })
                        .collect()
                })
                .unwrap_or_default(),
            model_names: row["names"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                        .collect()
                })
                .unwrap_or_default(),
            ..Default::default()
        };
        let base = Base {
            id: row["base"].as_str().unwrap().into(),
            args_json: row["args"].as_str().unwrap().into(),
            selected_models: strings(&row["sel"]),
            selected_model_details: row["dets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|d| ModelDetail {
                            model_id: d["M"].as_str().unwrap().into(),
                            display_model_id: d["D"].as_str().unwrap().into(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        let got = enabled_workers(&base, &config);
        let want = row["out"].as_array().cloned().unwrap_or_default();
        assert_eq!(got.len(), want.len(), "{row}");
        for (got, want) in got.iter().zip(&want) {
            assert_eq!(got.id, want["ID"].as_str().unwrap(), "{row}");
            assert_eq!(got.model_id, want["ModelID"].as_str().unwrap());
            assert_eq!(got.model_name, want["ModelName"].as_str().unwrap());
            assert_eq!(got.model_group_id, want["Group"].as_str().unwrap());
            assert_eq!(got.execution_mode, want["Mode"].as_str().unwrap());
            assert_eq!(got.args_json, want["Args"].as_str().unwrap(), "{row}");
            assert_eq!(got.tool_permission, perms(&want["Perms"]));
            assert_eq!(want["Queue"], "1m30s");
            assert_eq!(want["Timeout"], "30m0s");
            assert_eq!(got.queue_timeout.as_secs(), 90);
            assert_eq!(got.timeout.as_secs(), 1800);
        }
        if want.is_empty() {
            empty += 1
        } else {
            nonempty += 1
        }
    }
    assert!(nonempty > 150 && empty > 50, "{nonempty} {empty}");
}

#[test]
fn execution_modes_normalize() {
    assert_eq!(normalize_execution_mode(" CURSOR "), "cursor");
    assert_eq!(normalize_execution_mode("Local"), "local");
    assert_eq!(normalize_execution_mode(""), "auto");
    assert_eq!(normalize_execution_mode("x"), "auto");
}

fn request_config() -> WorkerConfig {
    WorkerConfig {
        enabled: true,
        groups: vec![
            ModelGroup {
                id: "fast".into(),
                enabled: true,
                model_ids: vec!["m1".into(), "m2".into()],
                execution_mode: "local".into(),
                tool_permissions: HashMap::from([("Read".into(), true), ("Write".into(), false)]),
                ..Default::default()
            },
            ModelGroup {
                id: "slow".into(),
                enabled: true,
                model_ids: vec!["m1".into()],
                execution_mode: "cursor".into(),
                tool_permissions: HashMap::new(),
                ..Default::default()
            },
        ],
        model_names: HashMap::from([("m1".into(), "Fast One".into())]),
        ..Default::default()
    }
}

fn base_request() -> cursor_backend::supervisor_aggregate::WorkerRequest {
    cursor_backend::supervisor_aggregate::WorkerRequest {
        id: "exec-1".into(),
        prompt: "the task prompt".into(),
        description: "the task".into(),
        workspace_hint: "/work".into(),
        args_json: br#"{"model":"original","prompt":"the task prompt"}"#.to_vec(),
        ..Default::default()
    }
}

#[test]
fn worker_requests_inherit_the_base_and_override_their_share() {
    let workers = enabled_worker_requests(&base_request(), &request_config());
    // fast×(m1,m2) + slow×(m1-cursor): the m1 dedup keys differ by mode.
    assert_eq!(workers.len(), 3);
    let first = &workers[0];
    assert_eq!(first.id, "exec-1-worker-1");
    assert_eq!(first.model_id, "m1");
    assert_eq!(first.model_name, "Fast One", "the configured display name");
    assert_eq!(first.model_group_id, "fast");
    assert_eq!(first.execution_mode, "local");
    // The base's own fields ride along unchanged.
    assert_eq!(first.prompt, "the task prompt");
    assert_eq!(first.description, "the task");
    assert_eq!(first.workspace_hint, "/work");
    // The group's permissions replace, the timeouts are the worker constants,
    // and the args carry the worker's model.
    assert_eq!(first.tool_permission.len(), 2);
    assert_eq!(first.queue_timeout, WORKER_QUEUE_TIMEOUT);
    assert_eq!(first.timeout, WORKER_TIMEOUT);
    let args: Value = serde_json::from_slice(&first.args_json).unwrap();
    assert_eq!(
        args["model"], "m1",
        "the args are rewritten to the worker model"
    );
    // The distinct execution mode makes the same model a distinct worker.
    assert_eq!(workers[2].execution_mode, "cursor");
    assert_eq!(workers[2].model_id, "m1");
}

#[test]
fn worker_requests_dedupe_identical_group_model_mode_triplets() {
    let mut config = request_config();
    config.groups[0].model_ids = vec!["m1".into(), "m1".into(), "m2".into()];
    let workers = enabled_worker_requests(&base_request(), &config);
    assert_eq!(
        workers.len(),
        3,
        "the duplicate m1 in the same group collapses"
    );
}

#[test]
fn worker_requests_honor_the_supervision_group_filter() {
    let mut config = request_config();
    config.supervision_enabled = true;
    config.worker_group_id = "slow".into();
    let workers = enabled_worker_requests(&base_request(), &config);
    assert_eq!(workers.len(), 1, "only the supervision worker group runs");
    assert_eq!(workers[0].model_group_id, "slow");
}

#[test]
fn worker_requests_filter_to_the_users_selected_models() {
    let mut base = base_request();
    base.selected_models = vec!["m2".into()];
    base.selected_model_details = vec![ModelDetail {
        model_id: "m2".into(),
        display_model_id: String::new(),
    }];
    let workers = enabled_worker_requests(&base, &request_config());
    assert!(
        workers.iter().all(|worker| worker.model_id == "m2"),
        "an explicit selection runs only what was picked: {:?}",
        workers
            .iter()
            .map(|worker| worker.model_id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(workers.len(), 1, "m2 exists only in the fast group");
}

#[test]
fn a_disabled_config_fans_out_to_nothing() {
    let mut config = request_config();
    config.enabled = false;
    assert!(enabled_worker_requests(&base_request(), &config).is_empty());
}
