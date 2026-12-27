//! Checks the delegation settings' normalization against the Go service, and
//! the reading of them from the saved configuration.

use std::collections::HashMap;

use cursor_backend::config::Config;
use cursor_backend::delegation_runtime::*;
use serde_json::{Map, Value, json};

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_owned()
}
fn i(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap()
}
fn b(v: &Value, k: &str) -> bool {
    v[k].as_bool().unwrap()
}
fn strings(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                .collect()
        })
        .unwrap_or_default()
}

fn read(v: &Value) -> RuntimeConfig {
    RuntimeConfig {
        enabled: b(v, "Enabled"),
        max_concurrency: i(v, "MaxConcurrency"),
        groups: v["Groups"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|g| ModelGroup {
                        id: s(g, "ID"),
                        name: s(g, "Name"),
                        enabled: b(g, "Enabled"),
                        model_ids: g["ModelIDs"]
                            .as_array()
                            .map(|a| a.iter().map(|x| x.as_str().unwrap().into()).collect())
                            .unwrap_or_default(),
                        default_model_id: s(g, "DefaultModelID"),
                        execution_mode: s(g, "ExecutionMode"),
                        tool_permissions: g["ToolPermissions"]
                            .as_object()
                            .map(|o| {
                                o.iter()
                                    .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        model_names: strings(&v["ModelNames"]),
        supervision_enabled: b(v, "SupervisionEnabled"),
        supervisor_model_id: s(v, "SupervisorModelID"),
        reviewer_model_id: s(v, "ReviewerModelID"),
        worker_group_id: s(v, "WorkerGroupID"),
        max_corrections: i(v, "MaxCorrections"),
        max_retries: i(v, "MaxRetries"),
        max_rounds: i(v, "MaxRounds"),
        allow_reassign: b(v, "AllowReassign"),
        allow_escalate: b(v, "AllowEscalate"),
        strict_unavailable: b(v, "StrictUnavailable"),
        vision_delegation_enabled: b(v, "VisionDelegationEnabled"),
        vision_model_id: s(v, "VisionModelID"),
        vision_mode: s(v, "VisionMode"),
        subagent_profiles: strings(&v["SubagentProfiles"]),
        executor_failover_limit: i(v, "ExecutorFailoverLimit"),
        executors: v["Executors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| Executor {
                        id: s(e, "ID"),
                        kind: s(e, "Kind"),
                        display_name: s(e, "DisplayName"),
                        enabled: b(e, "Enabled"),
                        priority: i(e, "Priority"),
                        executable: s(e, "Executable"),
                        probe_timeout_seconds: i(e, "ProbeTimeoutSeconds"),
                        execution_timeout_seconds: i(e, "ExecutionTimeoutSeconds"),
                        environment_variables: e["EnvironmentVariables"]
                            .as_array()
                            .map(|a| a.iter().map(|x| x.as_str().unwrap().into()).collect())
                            .unwrap_or_default(),
                        options: strings(&e["Options"]),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Go's nil and empty collections both mean none.
fn tidy(value: Value) -> Value {
    match value {
        Value::Array(items) if items.is_empty() => Value::Null,
        Value::Array(items) => Value::Array(items.into_iter().map(tidy).collect()),
        Value::Object(map) if map.is_empty() => Value::Null,
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, tidy(v)))
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

fn dump(c: &RuntimeConfig) -> Value {
    let map = |m: &HashMap<String, String>| json!(m);
    json!({
        "Enabled": c.enabled, "MaxConcurrency": c.max_concurrency,
        "Groups": c.groups.iter().map(|g| json!({"ID": g.id, "Name": g.name, "Enabled": g.enabled, "ModelIDs": g.model_ids,
            "DefaultModelID": g.default_model_id, "ExecutionMode": g.execution_mode, "ToolPermissions": g.tool_permissions})).collect::<Vec<_>>(),
        "ModelNames": map(&c.model_names), "SupervisionEnabled": c.supervision_enabled,
        "SupervisorModelID": c.supervisor_model_id, "ReviewerModelID": c.reviewer_model_id, "WorkerGroupID": c.worker_group_id,
        "MaxCorrections": c.max_corrections, "MaxRetries": c.max_retries, "MaxRounds": c.max_rounds,
        "AllowReassign": c.allow_reassign, "AllowEscalate": c.allow_escalate, "StrictUnavailable": c.strict_unavailable,
        "VisionDelegationEnabled": c.vision_delegation_enabled, "VisionModelID": c.vision_model_id, "VisionMode": c.vision_mode,
        "SubagentProfiles": map(&c.subagent_profiles), "ExecutorFailoverLimit": c.executor_failover_limit,
        "Executors": c.executors.iter().map(|e| json!({"ID": e.id, "Kind": e.kind, "DisplayName": e.display_name, "Enabled": e.enabled,
            "Priority": e.priority, "Executable": e.executable, "ProbeTimeoutSeconds": e.probe_timeout_seconds,
            "ExecutionTimeoutSeconds": e.execution_timeout_seconds, "EnvironmentVariables": e.environment_variables, "Options": e.options})).collect::<Vec<_>>(),
    })
}

#[test]
fn normalization_matches_go() {
    let mut count = 0;
    for line in include_str!("golden/delegation_runtime.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let got = read(&row["in"]).normalized();
        assert_eq!(tidy(dump(&got)), tidy(row["out"].clone()), "{row}");
        count += 1;
    }
    assert_eq!(count, 500);
}

#[test]
fn settings_are_read_from_the_saved_configuration() {
    let config: Config = serde_json::from_value(json!({
        "modelAdapters": [
            {"id": "  ", "displayName": "skipped"},
            {"id": " m1 ", "displayName": " Mini ", "modelID": "gpt-mini"},
            {"id": "m2", "displayName": " ", "modelID": " gpt-2 "},
            {"id": "m3"},
            {"id": "  ", "displayName": "skipped"}
        ],
        "delegation": {
            "enabled": true,
            "maxConcurrency": 0,
            "groups": [{"id": " g ", "name": " G ", "enabled": true, "modelIDs": ["m1", "m2"], "executionMode": " LOCAL ", "toolPermissions": {" Read ": true}}],
            "supervision": {"enabled": true, "workerGroupID": " g ", "supervisorModelID": " s "},
            "visionDelegation": {"enabled": true, "visionModelID": " ", "mode": " m "},
            "subagentProfiles": [{"subagentType": " explore ", "promptFragment": " be brief "}, {"subagentType": " "}, {"subagentType": "shell"}]
        }
    }))
    .unwrap();
    let runtime = RuntimeConfig::from_config(&config);
    assert_eq!(runtime.model_names["m1"], "Mini");
    assert_eq!(runtime.model_names["m2"], "gpt-2");
    assert_eq!(runtime.model_names["m3"], "m3");
    assert_eq!(runtime.model_names.len(), 3);
    assert_eq!(runtime.max_concurrency, 4);
    assert_eq!(runtime.groups[0].id, "g");
    assert_eq!(runtime.groups[0].execution_mode, "local");
    assert!(runtime.groups[0].tool_permissions["Read"]);
    assert_eq!(runtime.worker_group_id, "g");
    assert_eq!(runtime.supervisor_model_id, "s");
    assert!(
        !runtime.vision_delegation_enabled,
        "no vision model, no vision delegation"
    );
    assert_eq!(runtime.vision_mode, "m");
    assert_eq!(runtime.subagent_profiles["explore"], "be brief");
    // A profile with no text means none, and the normalization drops it.
    assert_eq!(runtime.subagent_profiles.len(), 1);
    assert_eq!(
        (
            runtime.max_corrections,
            runtime.max_retries,
            runtime.max_rounds
        ),
        (2, 1, 8)
    );
}
