//! The delegation settings as the running service reads them (Go
//! `delegation/config.go` and `Manager.DelegationRuntimeConfig`).

use std::collections::HashMap;

use crate::config;

pub const DEFAULT_SUPERVISION_CORRECTIONS: i64 = 2;
pub const DEFAULT_SUPERVISION_RETRIES: i64 = 1;
pub const DEFAULT_SUPERVISION_ROUNDS: i64 = 8;

/// Where a worker runs.
pub fn normalize_execution_mode(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "cursor" => "cursor",
        "local" => "local",
        _ => "auto",
    }
}

/// A set of models that run Task workers together.
#[derive(Clone, Debug, Default)]
pub struct ModelGroup {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub model_ids: Vec<String>,
    pub default_model_id: String,
    pub execution_mode: String,
    pub tool_permissions: HashMap<String, bool>,
}

/// An outside program that can run a worker.
#[derive(Clone, Debug, Default)]
pub struct Executor {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    pub enabled: bool,
    pub priority: i64,
    pub executable: String,
    pub probe_timeout_seconds: i64,
    pub execution_timeout_seconds: i64,
    pub environment_variables: Vec<String>,
    pub options: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeConfig {
    pub enabled: bool,
    pub max_concurrency: i64,
    pub groups: Vec<ModelGroup>,
    pub model_names: HashMap<String, String>,
    pub supervision_enabled: bool,
    pub supervisor_model_id: String,
    pub reviewer_model_id: String,
    pub worker_group_id: String,
    pub max_corrections: i64,
    pub max_retries: i64,
    pub max_rounds: i64,
    pub allow_reassign: bool,
    pub allow_escalate: bool,
    pub strict_unavailable: bool,
    pub vision_delegation_enabled: bool,
    pub vision_model_id: String,
    pub vision_mode: String,
    /// Subagent type to the role text injected for it.
    pub subagent_profiles: HashMap<String, String>,
    pub executor_failover_limit: i64,
    pub executors: Vec<Executor>,
}

fn positive(value: i64, fallback: i64) -> i64 {
    if value > 0 { value } else { fallback }
}

fn clean_permissions(input: &HashMap<String, bool>) -> HashMap<String, bool> {
    input
        .iter()
        .filter(|(key, _)| !key.trim().is_empty())
        .map(|(key, value)| (key.trim().to_owned(), *value))
        .collect()
}

fn clean_strings(input: &HashMap<String, String>) -> HashMap<String, String> {
    input
        .iter()
        .filter(|(key, value)| !key.trim().is_empty() && !value.trim().is_empty())
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

impl RuntimeConfig {
    /// The settings with blanks trimmed, limits defaulted, and the options
    /// that depend on another switched off when that one is.
    pub fn normalized(mut self) -> Self {
        self.max_concurrency = positive(
            self.max_concurrency,
            crate::delegation_scheduler::DEFAULT_MAX_CONCURRENCY as i64,
        );
        self.supervisor_model_id = self.supervisor_model_id.trim().into();
        self.reviewer_model_id = self.reviewer_model_id.trim().into();
        self.worker_group_id = self.worker_group_id.trim().into();
        self.max_corrections = positive(self.max_corrections, DEFAULT_SUPERVISION_CORRECTIONS);
        self.max_retries = positive(self.max_retries, DEFAULT_SUPERVISION_RETRIES);
        self.max_rounds = positive(self.max_rounds, DEFAULT_SUPERVISION_ROUNDS);
        self.vision_model_id = self.vision_model_id.trim().into();
        self.vision_mode = self.vision_mode.trim().into();
        if !self.enabled {
            self.supervision_enabled = false;
        }
        // Vision delegation stands alone: only a model to see with matters.
        if self.vision_model_id.is_empty() {
            self.vision_delegation_enabled = false;
        }
        for group in &mut self.groups {
            group.id = group.id.trim().into();
            group.name = group.name.trim().into();
            group.default_model_id = group.default_model_id.trim().into();
            group.execution_mode = normalize_execution_mode(&group.execution_mode).into();
            group.tool_permissions = clean_permissions(&group.tool_permissions);
        }
        self.model_names = clean_strings(&self.model_names);
        self.subagent_profiles = clean_strings(&self.subagent_profiles);
        for executor in &mut self.executors {
            executor.options = clean_strings(&executor.options);
        }
        self
    }

    /// Reads the settings from the saved configuration.
    pub fn from_config(config: &config::Config) -> Self {
        let current = &config.delegation;
        let mut model_names = HashMap::new();
        for adapter in &config.model_adapters {
            let id = adapter.id.trim();
            if id.is_empty() {
                continue;
            }
            let name = [adapter.display_name.trim(), adapter.model_id.trim(), id]
                .into_iter()
                .find(|name| !name.is_empty())
                .unwrap_or("");
            model_names.insert(id.to_owned(), name.to_owned());
        }
        let mut subagent_profiles = HashMap::new();
        for item in &current.subagent_profiles {
            let kind = item.subagent_type.trim();
            if !kind.is_empty() {
                subagent_profiles.insert(kind.to_owned(), item.prompt_fragment.trim().to_owned());
            }
        }
        RuntimeConfig {
            enabled: current.enabled,
            max_concurrency: current.max_concurrency,
            groups: current
                .groups
                .iter()
                .map(|group| ModelGroup {
                    id: group.id.trim().into(),
                    name: group.name.trim().into(),
                    enabled: group.enabled,
                    model_ids: group.model_ids.clone(),
                    default_model_id: group.default_model_id.trim().into(),
                    execution_mode: normalize_execution_mode(&group.execution_mode).into(),
                    tool_permissions: group
                        .tool_permissions
                        .iter()
                        .map(|(key, value)| (key.clone(), *value))
                        .collect(),
                })
                .collect(),
            model_names,
            supervision_enabled: current.supervision.enabled,
            supervisor_model_id: current.supervision.supervisor_model_id.trim().into(),
            reviewer_model_id: current.supervision.reviewer_model_id.trim().into(),
            worker_group_id: current.supervision.worker_group_id.trim().into(),
            max_corrections: current.supervision.max_corrections,
            max_retries: current.supervision.max_retries,
            max_rounds: current.supervision.max_rounds,
            allow_reassign: current.supervision.allow_reassign,
            allow_escalate: current.supervision.allow_escalate,
            strict_unavailable: current.supervision.strict_unavailable,
            vision_delegation_enabled: current.vision_delegation.enabled,
            vision_model_id: current.vision_delegation.vision_model_id.trim().into(),
            vision_mode: current.vision_delegation.mode.trim().into(),
            subagent_profiles,
            executor_failover_limit: current.executor_failover_limit,
            executors: current
                .executors
                .iter()
                .map(|executor| Executor {
                    id: executor.id.clone(),
                    kind: executor.kind.clone(),
                    display_name: executor.display_name.clone(),
                    enabled: executor.enabled,
                    priority: executor.priority,
                    executable: executor.executable.clone(),
                    probe_timeout_seconds: executor.probe_timeout_seconds,
                    execution_timeout_seconds: executor.execution_timeout_seconds,
                    environment_variables: executor.environment_variables.clone(),
                    options: executor
                        .options
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                })
                .collect(),
        }
        .normalized()
    }
}
