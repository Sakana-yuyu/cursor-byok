//! Hot-reloading configuration manager (Go `internal/backend/server/config/manager.go`).

use cursor_core::runtime::GrokBuildChoice;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use serde_json::Value;

use crate::model::channel::ResolvedChannel;

use super::{Config, ConfigError, DelegationConfig, ModelAdapterConfig, Store, default_config};

const MAX_ROUTING_DECISIONS: usize = 500;

type Subscriber = Arc<dyn Fn(Config) + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Thread-safe, hot-reloading view over `config.yaml`.
pub struct ConfigManager {
    store: Option<Store>,
    pub(super) writes: Mutex<()>,
    pub(super) grok_chats: Mutex<HashMap<(String, String), GrokBuildChoice>>,
    current: RwLock<Config>,
    last_stamp: Mutex<Option<FileStamp>>,
    subscribers: Mutex<Vec<Subscriber>>,
    routing_decisions: Mutex<VecDeque<Value>>,
    routing_metrics: RwLock<Option<Value>>,
}

impl std::fmt::Debug for ConfigManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigManager")
            .field("has_store", &self.store.is_some())
            .finish_non_exhaustive()
    }
}

impl ConfigManager {
    /// Opens a config store, loads (or creates) `config.yaml`, and starts tracking changes.
    pub fn new(store: Store) -> Result<Self, ConfigError> {
        let cfg = store.load()?;
        let stamp = file_stamp(store.path());
        Ok(Self {
            store: Some(store),
            writes: Mutex::default(),
            grok_chats: Mutex::default(),
            current: RwLock::new(cfg),
            last_stamp: Mutex::new(stamp),
            subscribers: Mutex::new(Vec::new()),
            routing_decisions: Mutex::new(VecDeque::new()),
            routing_metrics: RwLock::new(None),
        })
    }

    /// In-memory manager backed by no file on disk (useful for tests or degraded startup).
    pub fn in_memory(config: Config) -> Self {
        Self {
            store: None,
            writes: Mutex::default(),
            grok_chats: Mutex::default(),
            current: RwLock::new(config),
            last_stamp: Mutex::new(None),
            subscribers: Mutex::new(Vec::new()),
            routing_decisions: Mutex::new(VecDeque::new()),
            routing_metrics: RwLock::new(None),
        }
    }

    /// Returns the latest configuration, hot-reloading from disk if the file changed.
    pub fn current(&self) -> Config {
        self.reload_if_changed();
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Explicitly loads from disk (or returns the in-memory config).
    pub fn load(&self) -> Result<Config, ConfigError> {
        let Some(store) = self.store.as_ref() else {
            return Ok(self.current());
        };
        let _guard = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = store.load()?;
        let stamp = file_stamp(store.path());
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
        *self.last_stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
        Ok(cfg)
    }

    /// Normalizes, persists, and broadcasts a new configuration.
    pub fn save(&self, config: &Config) -> Result<Config, ConfigError> {
        let guard = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self.save_locked(config)?;
        drop(guard);
        self.notify(&saved);
        Ok(saved)
    }

    // 对话菜单只更新对应资料的默认渠道，和普通保存、热重载共用写锁。
    pub(super) fn snapshot_locked(&self) -> Option<Config> {
        if self.store.as_ref().is_some_and(|store| {
            *self.last_stamp.lock().unwrap_or_else(|e| e.into_inner()) != file_stamp(store.path())
        }) {
            return None;
        }
        Some(
            self.current
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        )
    }

    pub(super) fn save_locked(&self, config: &Config) -> Result<Config, ConfigError> {
        let saved = match self.store.as_ref() {
            Some(store) => {
                let normalized = store.save(config)?;
                let stamp = file_stamp(store.path());
                *self.last_stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
                normalized
            }
            None => super::normalize(config)?,
        };
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = saved.clone();
        Ok(saved)
    }

    /// Registers a callback invoked whenever configuration is saved or hot-reloaded.
    pub fn subscribe(&self, listener: impl Fn(Config) + Send + Sync + 'static) {
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(listener));
    }

    pub fn get_delegation_config(&self) -> DelegationConfig {
        self.current().delegation
    }

    pub fn save_delegation_config(
        &self,
        delegation: DelegationConfig,
    ) -> Result<DelegationConfig, ConfigError> {
        let mut cfg = self.current();
        cfg.delegation = delegation;
        let saved = self.save(&cfg)?;
        Ok(saved.delegation)
    }

    /// Whether the proxy should route Cursor requests to the local backend.
    pub fn routes_locally(&self) -> bool {
        let mode = self.current().routing.mode.trim().to_ascii_lowercase();
        mode.is_empty() || mode == "local"
    }

    /// Resolves configured channels matching `model_id` (by adapter id, display name, or model_id).
    pub fn resolve_channels(&self, model_id: &str) -> Vec<ResolvedChannel> {
        let cfg = self.current();
        let wanted = model_id.trim();
        let mut exact = Vec::new();
        let mut fallback = Vec::new();
        for adapter in &cfg.model_adapters {
            if adapter.disabled {
                continue;
            }
            if !wanted.is_empty()
                && (adapter.id.eq_ignore_ascii_case(wanted)
                    || adapter.display_name.eq_ignore_ascii_case(wanted)
                    || adapter.model_id.eq_ignore_ascii_case(wanted))
            {
                exact.extend(adapter_to_channels(adapter));
            } else if wanted.is_empty() {
                fallback.extend(adapter_to_channels(adapter));
            }
        }
        if !exact.is_empty() {
            return exact;
        }
        if !fallback.is_empty() {
            return fallback;
        }
        // Fallback: if wanted was not matched by exact name, match prefix/substring or return first enabled.
        for adapter in &cfg.model_adapters {
            if !adapter.disabled {
                fallback.extend(adapter_to_channels(adapter));
            }
        }
        fallback
    }

    pub fn record_routing_decision(&self, decision: Value) {
        let mut history = self
            .routing_decisions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        history.push_back(decision);
        while history.len() > MAX_ROUTING_DECISIONS {
            history.pop_front();
        }
    }

    pub fn routing_decisions(&self, limit: usize) -> Vec<Value> {
        let history = self
            .routing_decisions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cap = if limit == 0 {
            history.len()
        } else {
            limit.min(history.len())
        };
        history.iter().rev().take(cap).cloned().collect()
    }

    pub fn set_routing_metrics_snapshot(&self, snapshot: Option<Value>) {
        *self
            .routing_metrics
            .write()
            .unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    pub fn candidate_metrics(&self, channel_id: &str) -> Option<Value> {
        let guard = self
            .routing_metrics
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let snapshot = guard.as_ref()?;
        snapshot
            .get("channels")
            .and_then(|c| c.get(channel_id))
            .cloned()
    }

    fn reload_if_changed(&self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let guard = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = file_stamp(store.path());
        {
            let last = self.last_stamp.lock().unwrap_or_else(|e| e.into_inner());
            if *last == stamp {
                return;
            }
        }
        if let Ok(reloaded) = store.load() {
            *self.current.write().unwrap_or_else(|e| e.into_inner()) = reloaded.clone();
            *self.last_stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
            drop(guard);
            self.notify(&reloaded);
        }
    }

    pub(super) fn notify(&self, config: &Config) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for listener in listeners {
            listener(config.clone());
        }
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::in_memory(default_config())
    }
}

/// Expands one `ModelAdapterConfig` (which may carry multiple API keys) into `ResolvedChannel`s.
pub fn adapter_to_channels(adapter: &ModelAdapterConfig) -> Vec<ResolvedChannel> {
    let mut keys: Vec<String> = Vec::new();
    if !adapter.api_key.trim().is_empty() {
        keys.push(adapter.api_key.trim().to_string());
    }
    for key in &adapter.api_keys {
        let trimmed = key.trim();
        if !trimmed.is_empty() && !keys.iter().any(|k| k == trimmed) {
            keys.push(trimmed.to_string());
        }
    }
    if keys.is_empty() {
        keys.push(String::new());
    }
    let multi = keys.len() > 1;
    keys.into_iter()
        .enumerate()
        .map(|(idx, api_key)| {
            let id = if multi {
                format!("{}#{}", adapter.id, idx + 1)
            } else {
                adapter.id.clone()
            };
            ResolvedChannel {
                id,
                name: adapter.display_name.clone(),
                group_name: adapter.group_name.clone(),
                provider: adapter.kind.clone(),
                protocol_mode: adapter.protocol_mode.clone(),
                protocol_group: adapter.protocol_group.clone(),
                base_url: adapter.base_url.clone(),
                api_key,
                model: adapter.model_id.clone(),
                context_window_tokens: adapter.context_window_tokens,
                max_tokens: adapter.max_completion_tokens,
                reasoning_effort: adapter.reasoning_effort.clone(),
                custom_thinking_efforts: adapter.custom_thinking_efforts.clone(),
                openai_endpoint: adapter.open_ai_endpoint.clone(),
                openai_request_group: adapter.open_ai_request_group.clone(),
                openai_extra_params_enabled: adapter.open_ai_extra_params_enabled,
                openai_extra_params_json: adapter.open_ai_extra_params_json.clone(),
                custom_headers_enabled: adapter.custom_headers_enabled,
                custom_headers_json: adapter.custom_headers_json.clone(),
                anthropic_extra_params_enabled: adapter.anthropic_extra_params_enabled,
                anthropic_extra_params_json: adapter.anthropic_extra_params_json.clone(),
                anthropic_auth_mode: adapter.anthropic_auth_mode.clone(),
                anthropic_max_tokens: adapter.anthropic_max_tokens,
                anthropic_thinking_effort: adapter.anthropic_thinking_effort.clone(),
                fast_mode: adapter.fast_mode,
                openai_service_tier: adapter.open_ai_service_tier.clone(),
                tool_call_mode: adapter.tool_call_mode.clone(),
                thinking_budget_tokens: adapter.thinking_budget_tokens,
                max_concurrency_per_key: adapter.max_concurrency_per_key.max(0) as usize,
            }
        })
        .collect()
}
