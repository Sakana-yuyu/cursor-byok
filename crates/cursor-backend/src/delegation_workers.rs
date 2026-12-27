//! Which workers a delegated Task fans out to (Go `enabledWorkers` in
//! `delegation_multitask.go`, with the runtime config it reads).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::delegation_aggregate::{ModelDetail, model_selected, rewrite_worker_model};

/// How long a worker may wait for a slot.
pub const WORKER_QUEUE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a worker may run.
pub const WORKER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub use crate::delegation_runtime::{
    ModelGroup, RuntimeConfig as WorkerConfig, normalize_execution_mode,
};

/// The Task a worker is made from.
#[derive(Clone, Debug, Default)]
pub struct Base {
    pub id: String,
    pub args_json: String,
    pub selected_models: Vec<String>,
    pub selected_model_details: Vec<ModelDetail>,
}

/// One model's share of a Task.
#[derive(Clone, Debug, PartialEq)]
pub struct Worker {
    pub id: String,
    pub model_id: String,
    pub model_name: String,
    pub model_group_id: String,
    pub execution_mode: String,
    pub tool_permission: HashMap<String, bool>,
    pub queue_timeout: Duration,
    pub timeout: Duration,
    pub args_json: String,
}

fn selected_in_config(config: &WorkerConfig, base: &Base) -> bool {
    !base.selected_models.is_empty()
        && config
            .groups
            .iter()
            .filter(|group| group.enabled)
            .flat_map(|group| &group.model_ids)
            .any(|id| model_selected(&base.selected_models, &base.selected_model_details, id))
}

/// The permissions of a group without blank names.
fn clone_permissions(source: &HashMap<String, bool>) -> HashMap<String, bool> {
    source
        .iter()
        .filter(|(name, _)| !name.trim().is_empty())
        .map(|(name, allowed)| (name.trim().to_owned(), *allowed))
        .collect()
}

/// One worker for each distinct model of each enabled group, in order. When
/// supervision names a worker group only that group counts, and when the
/// user picked subagent models that the settings know, only those run.
pub fn enabled_workers(base: &Base, config: &WorkerConfig) -> Vec<Worker> {
    if !config.enabled {
        return Vec::new();
    }
    let filter_selected = selected_in_config(config, base);
    let mut workers: Vec<Worker> = Vec::new();
    let mut seen = HashSet::new();
    for group in config.groups.iter().filter(|group| group.enabled) {
        if config.supervision_enabled
            && !config.worker_group_id.is_empty()
            && group.id.trim() != config.worker_group_id
        {
            continue;
        }
        for model_id in &group.model_ids {
            let model_id = model_id.trim();
            if model_id.is_empty() {
                continue;
            }
            if filter_selected
                && !model_selected(
                    &base.selected_models,
                    &base.selected_model_details,
                    model_id,
                )
            {
                continue;
            }
            let mode = normalize_execution_mode(&group.execution_mode);
            if !seen.insert((group.id.clone(), model_id.to_owned(), mode)) {
                continue;
            }
            let name = config
                .model_names
                .get(model_id)
                .filter(|name| !name.is_empty())
                .map_or(model_id, String::as_str);
            workers.push(Worker {
                id: format!("{}-worker-{}", base.id, workers.len() + 1),
                model_id: model_id.to_owned(),
                model_name: name.to_owned(),
                model_group_id: group.id.trim().to_owned(),
                execution_mode: mode.to_owned(),
                tool_permission: clone_permissions(&group.tool_permissions),
                queue_timeout: WORKER_QUEUE_TIMEOUT,
                timeout: WORKER_TIMEOUT,
                args_json: rewrite_worker_model(&base.args_json, model_id),
            });
        }
    }
    workers
}

/// The same fan-out over the scheduler-ready request type (Go `worker :=
/// base` in `enabledWorkers`): every worker inherits the base request whole
/// and overrides only what its group and model mean. The slim
/// [`enabled_workers`] predates the supervised pipeline; this is the version
/// the dispatch feeds the coordinator.
pub fn enabled_worker_requests(
    base: &crate::supervisor_aggregate::WorkerRequest,
    config: &WorkerConfig,
) -> Vec<crate::supervisor_aggregate::WorkerRequest> {
    use crate::supervisor_aggregate::WorkerRequest;
    if !config.enabled {
        return Vec::new();
    }
    let selection_base = Base {
        id: base.id.clone(),
        args_json: String::new(),
        selected_models: base.selected_models.clone(),
        selected_model_details: base.selected_model_details.clone(),
    };
    let filter_selected = selected_in_config(config, &selection_base);
    let mut workers: Vec<WorkerRequest> = Vec::new();
    let mut seen = HashSet::new();
    for group in config.groups.iter().filter(|group| group.enabled) {
        if config.supervision_enabled
            && !config.worker_group_id.is_empty()
            && group.id.trim() != config.worker_group_id
        {
            continue;
        }
        for model_id in &group.model_ids {
            let model_id = model_id.trim();
            if model_id.is_empty() {
                continue;
            }
            if filter_selected
                && !model_selected(
                    &base.selected_models,
                    &base.selected_model_details,
                    model_id,
                )
            {
                continue;
            }
            let mode = normalize_execution_mode(&group.execution_mode);
            if !seen.insert((group.id.clone(), model_id.to_owned(), mode)) {
                continue;
            }
            let name = config
                .model_names
                .get(model_id)
                .filter(|name| !name.is_empty())
                .map_or(model_id, String::as_str);
            let mut worker = base.clone();
            worker.id = format!("{}-worker-{}", base.id, workers.len() + 1);
            worker.model_id = model_id.to_owned();
            worker.model_name = name.to_owned();
            worker.model_group_id = group.id.trim().to_owned();
            worker.execution_mode = mode.to_owned();
            worker.tool_permission = clone_permissions(&group.tool_permissions)
                .into_iter()
                .collect();
            worker.queue_timeout = WORKER_QUEUE_TIMEOUT;
            worker.timeout = WORKER_TIMEOUT;
            worker.args_json =
                rewrite_worker_model(&String::from_utf8_lossy(&base.args_json), model_id)
                    .into_bytes();
            workers.push(worker);
        }
    }
    workers
}
