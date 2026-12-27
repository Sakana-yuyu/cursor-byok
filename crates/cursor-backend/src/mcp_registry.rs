//! The MCP runtime registry (Go `mcp_registry.go`): explicitly connected
//! MCP sessions by runtime scope. Scanning is read-only — only `connect`
//! may start a process or perform network I/O.
//!
//! What a session is — the protocol client over a stdio process or an
//! HTTP endpoint — is injected as the connector: the registry is the
//! lifecycle around it (trust at the boundary, generations against
//! replacement races, capability batch health), not the wire.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::config::McpTrustRecord;
use crate::mcp_error::sanitize_runtime_error;
use crate::mcp_scanner::{
    McpServerConfig, normalize_runtime_scope, runtime_entry_key, runtime_scope,
};
use crate::mcp_trust::{fingerprint, require_trust};
use crate::supervisor_coordinator::BoxFuture;

/// Go `mcpConnectTimeout`.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Go `mcpOperationTimeout`.
pub const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);
/// Go `mcpAutoConnectCooldown`: after a failed silent connect the hot path
/// leaves the server alone for this long.
pub const AUTO_CONNECT_COOLDOWN: Duration = Duration::from_secs(30);

/// The states an entry reports (Go `MCPRuntimeStatus`).
pub mod status {
    pub const DISCONNECTED: &str = "disconnected";
    pub const CONNECTING: &str = "connecting";
    pub const CONNECTED: &str = "connected";
    pub const DEGRADED: &str = "degraded";
    pub const ERROR: &str = "error";
}

/// One server as the outside reads it (Go `MCPRuntimeSnapshot`).
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub identifier: String,
    pub name: String,
    pub source: String,
    pub scope: String,
    pub transport: String,
    pub command: String,
    pub url: String,
    pub status: String,
    /// A coarse non-secret shape hash, not runtime identity.
    pub config_fingerprint: String,
    pub capability_status: String,
    pub tool_count: usize,
    pub last_error: String,
    pub connected_at: Option<OffsetDateTime>,
    pub last_checked_at: Option<OffsetDateTime>,
    pub updated_at: Option<OffsetDateTime>,
    pub runtime_scope: String,
}

/// What a connected session can do. The production one speaks the MCP
/// protocol; the tests script it.
pub trait Session: Send {
    /// Closes the session; the error text if closing failed.
    fn close(&mut self) -> BoxFuture<'_, Option<String>>;
    fn call_tool(&mut self, name: &str, arguments: &Value) -> BoxFuture<'_, Result<Value, String>>;
    /// One page: the resources and the cursor of the next page, or none.
    fn list_resources(&mut self, cursor: &str) -> BoxFuture<'_, Result<ResourcePage, String>>;
    fn read_resource(&mut self, uri: &str) -> BoxFuture<'_, Result<Value, String>>;
}

/// What connecting yields: the session and the tools it advertised.
pub struct Connected {
    pub session: Box<dyn Session>,
    pub tools: Vec<cursor_proto::agent::v1::McpToolDescriptor>,
}

/// A session shared between the entry that owns it and the capability
/// calls in flight (Go hands the session pointer out of the lock). The
/// mutex serializes the calls of one server; the batch health accounting
/// is the registry's either way.
pub type SharedSession = Arc<tokio::sync::Mutex<Box<dyn Session>>>;

/// One page of a resources listing: the resources and the cursor of the
/// next page, if any.
pub type ResourcePage = (Vec<Value>, Option<String>);

/// How a server is connected (Go `connectMCPRuntime`); injected so the
/// wire protocol is a piece of its own.
pub type Connector =
    Arc<dyn Fn(McpServerConfig) -> BoxFuture<'static, Result<Connected, String>> + Send + Sync>;

struct Entry {
    config: McpServerConfig,
    status: &'static str,
    capability_status: &'static str,
    session: Option<SharedSession>,
    tools: Vec<cursor_proto::agent::v1::McpToolDescriptor>,
    last_error: String,
    connected_at: Option<OffsetDateTime>,
    last_checked_at: Option<OffsetDateTime>,
    updated_at: Option<OffsetDateTime>,
    last_connect_attempt_at: Option<OffsetDateTime>,
    connect_cancel: Option<watch::Sender<bool>>,
    generation: u64,
    active_capability_operations: usize,
    capability_batch_failed: bool,
    capability_batch_error: String,
}

/// A capability call in flight, detached from the entry lock.
struct CapabilityOperation {
    key: String,
    generation: u64,
    config: McpServerConfig,
}

/// The registry (Go `MCPRuntimeRegistry`).
pub struct Registry {
    inner: Mutex<Inner>,
    connector: Connector,
    /// The generation counter. Every use is under the entries lock, so
    /// the atomic is for the borrow checker, not for the ordering.
    generation: std::sync::atomic::AtomicU64,
}

struct Inner {
    entries: HashMap<String, Entry>,
    closed: bool,
    trust_resolver: Option<Arc<dyn Fn() -> Vec<McpTrustRecord> + Send + Sync>>,
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// Go `sameMCPRuntimeConfig`: full equality including secret-bearing
/// fields — the exact identity boundary for runtime replacement — with
/// the runtime scope normalized first.
fn same_config(left: &McpServerConfig, right: &McpServerConfig) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    left.runtime_scope = normalize_runtime_scope(&left.runtime_scope);
    right.runtime_scope = normalize_runtime_scope(&right.runtime_scope);
    left == right
}

/// Go `appendMCPRuntimeCapabilityError`.
fn append_capability_error(current: &str, next: &str) -> String {
    let current = current.trim();
    let next = next.trim();
    if next.is_empty() || current == next {
        return current.to_owned();
    }
    if current.is_empty() {
        return crate::mcp_error::truncate_runtime(next);
    }
    crate::mcp_error::truncate_runtime(&format!("{current}; {next}"))
}

fn snapshot(entry: &Entry) -> Snapshot {
    Snapshot {
        identifier: entry.config.identifier.clone(),
        name: entry.config.name.clone(),
        source: entry.config.source.clone(),
        scope: entry.config.scope.as_str().into(),
        transport: entry.config.transport.clone(),
        command: crate::mcp_scanner::command_basename(&entry.config.command),
        url: crate::mcp_scanner::url_origin(&entry.config.url),
        status: entry.status.into(),
        config_fingerprint: fingerprint(&entry.config),
        capability_status: entry.capability_status.into(),
        tool_count: entry.tools.len(),
        last_error: entry.last_error.clone(),
        connected_at: entry.connected_at,
        last_checked_at: entry.last_checked_at,
        updated_at: entry.updated_at,
        runtime_scope: normalize_runtime_scope(&entry.config.runtime_scope),
    }
}

impl Registry {
    pub fn new(connector: Connector) -> Self {
        Registry {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                closed: false,
                trust_resolver: None,
            }),
            connector,
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Go `nextGenerationLocked`: 0 is never a generation.
    fn next_generation(&self) -> u64 {
        let next = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if next == 0 {
            return self.next_generation();
        }
        next
    }

    /// Go `SetTrustResolver`: the live read-only source of persisted
    /// grants, evaluated only at a connection boundary.
    pub fn set_trust_resolver(&self, resolver: Arc<dyn Fn() -> Vec<McpTrustRecord> + Send + Sync>) {
        self.state().trust_resolver = Some(resolver);
    }

    /// Go `ReplaceScope`: synchronizes one authoritative runtime scope
    /// without touching other workspaces. Stale sessions close after the
    /// lock is released.
    pub fn replace_scope(&self, scope: &str, configs: Vec<McpServerConfig>) {
        let scope = normalize_runtime_scope(scope);
        let now = now();
        let mut next: HashMap<String, McpServerConfig> = HashMap::new();
        for mut config in configs {
            let id = config.identifier.trim().to_lowercase();
            if id.is_empty() {
                continue;
            }
            config.runtime_scope = scope.clone();
            next.insert(id, config);
        }
        let mut stale: Vec<SharedSession> = Vec::new();
        let mut stale_cancels: Vec<watch::Sender<bool>> = Vec::new();
        {
            let mut inner = self.state();
            if inner.closed {
                return;
            }
            let keys: Vec<String> = inner
                .entries
                .iter()
                .filter(|(_, entry)| normalize_runtime_scope(&entry.config.runtime_scope) == scope)
                .map(|(key, _)| key.clone())
                .collect();
            for key in keys {
                let entry = &inner.entries[&key];
                let id = entry.config.identifier.trim().to_lowercase();
                let keep = next
                    .get(&id)
                    .is_some_and(|config| same_config(&entry.config, config));
                if keep {
                    continue;
                }
                let mut entry = inner.entries.remove(&key).unwrap();
                entry.generation = self.next_generation();
                if let Some(session) = entry.session.take() {
                    stale.push(session);
                }
                if let Some(cancel) = entry.connect_cancel.take() {
                    stale_cancels.push(cancel);
                }
            }
            for (id, config) in next {
                let key = runtime_entry_key(&scope, &id);
                if inner.entries.contains_key(&key) {
                    continue;
                }
                let generation = self.next_generation();
                inner.entries.insert(
                    key,
                    Entry {
                        config,
                        status: status::DISCONNECTED,
                        capability_status: status::DISCONNECTED,
                        session: None,
                        tools: Vec::new(),
                        last_error: String::new(),
                        connected_at: None,
                        last_checked_at: None,
                        updated_at: Some(now),
                        last_connect_attempt_at: None,
                        connect_cancel: None,
                        generation,
                        active_capability_operations: 0,
                        capability_batch_failed: false,
                        capability_batch_error: String::new(),
                    },
                );
            }
        }
        for cancel in stale_cancels {
            let _ = cancel.send(true);
        }
        for session in stale {
            close_shared_detached(session);
        }
    }

    /// Go `Connect`: checks trust at the boundary, connects with the
    /// timeout, and only adopts the session when the entry is still the
    /// one the connect started on.
    pub async fn connect(&self, scope: &str, identifier: &str) -> Result<(), String> {
        let scope = normalize_runtime_scope(scope);
        let id = identifier.trim().to_lowercase();
        if id.is_empty() {
            return Err("mcp server identifier is required".into());
        }
        let key = runtime_entry_key(&scope, &id);
        let (config, generation, cancel_rx, previous_cancel) = {
            let mut inner = self.state();
            let trust_records = inner
                .trust_resolver
                .as_ref()
                .map(|resolver| resolver())
                .unwrap_or_default();
            let Some(entry) = inner.entries.get_mut(&key) else {
                return Err(format!(
                    "mcp server {identifier:?} not found in runtime scope {scope:?}"
                ));
            };
            let config = entry.config.clone();
            if let Err(failure) = require_trust(&config, &trust_records) {
                return Err(format!("{failure:?}"));
            }
            if entry.status == status::CONNECTED && entry.session.is_some() {
                return Ok(());
            }
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let previous_cancel = entry.connect_cancel.replace(cancel_tx);
            entry.generation = self.next_generation();
            let generation = entry.generation;
            entry.status = status::CONNECTING;
            entry.capability_status = status::CONNECTING;
            entry.active_capability_operations = 0;
            entry.capability_batch_failed = false;
            entry.capability_batch_error = String::new();
            entry.last_error = String::new();
            entry.last_checked_at = Some(now());
            entry.updated_at = Some(now());
            entry.last_connect_attempt_at = Some(now());
            (config, generation, cancel_rx, previous_cancel)
        };
        if let Some(previous) = previous_cancel {
            let _ = previous.send(true);
        }

        let connect = (self.connector)(config.clone());
        let result = connect_with_cancel(connect, cancel_rx).await;
        let finished = now();

        // The adoption, in one lock acquisition: a session that connects
        // too late — the entry was replaced, reconfigured or closed under
        // it — closes instead of being adopted.
        let (outcome, mut orphan_session, mut old_session) = {
            let mut inner = self.state();
            let valid = inner.entries.get(&key).is_some_and(|entry| {
                entry.generation == generation
                    && same_config(&entry.config, &config)
                    && !inner.closed
            });
            if !valid {
                let error = match &result {
                    Err(error) => sanitize_runtime_error(error, &config),
                    Ok(_) => format!(
                        "mcp server {identifier:?} changed while connecting in runtime scope {scope:?}"
                    ),
                };
                let orphan = result.ok().map(|connected| connected.session);
                (Err(error), orphan, None)
            } else {
                let entry = inner.entries.get_mut(&key).unwrap();
                entry.last_checked_at = Some(finished);
                entry.updated_at = Some(finished);
                entry.connect_cancel = None;
                match result {
                    Err(error) => {
                        let sanitized = sanitize_runtime_error(&error, &config);
                        entry.status = status::ERROR;
                        entry.capability_status = status::ERROR;
                        entry.last_error = sanitized.clone();
                        entry.session = None;
                        entry.tools = Vec::new();
                        (Err(sanitized), None, None)
                    }
                    Ok(connected) => {
                        let old_session = entry.session.take();
                        entry.session = Some(std::sync::Arc::new(tokio::sync::Mutex::new(
                            connected.session,
                        )));
                        entry.tools = connected.tools;
                        entry.status = status::CONNECTED;
                        entry.capability_status = status::CONNECTED;
                        entry.active_capability_operations = 0;
                        entry.capability_batch_failed = false;
                        entry.capability_batch_error = String::new();
                        entry.last_error = String::new();
                        entry.connected_at = Some(finished);
                        (Ok(()), None, old_session)
                    }
                }
            }
        };
        if let Some(session) = orphan_session.take() {
            close_detached(session);
        }
        if let Some(session) = old_session.take() {
            close_shared_detached(session);
        }
        outcome
    }

    /// Go `Disconnect`: the entry goes back to disconnected, the session
    /// closes outside the lock, and a close failure is remembered when
    /// the entry is still the one that disconnected.
    pub async fn disconnect(&self, scope: &str, identifier: &str) -> Result<(), String> {
        let scope = normalize_runtime_scope(scope);
        let id = identifier.trim().to_lowercase();
        let key = runtime_entry_key(&scope, &id);
        let (config, generation, session, connect_cancel) = {
            let mut inner = self.state();
            let Some(entry) = inner.entries.get_mut(&key) else {
                return Err(format!(
                    "mcp server {identifier:?} not found in runtime scope {scope:?}"
                ));
            };
            entry.generation = self.next_generation();
            let generation = entry.generation;
            let config = entry.config.clone();
            let session = entry.session.take();
            let connect_cancel = entry.connect_cancel.take();
            entry.tools = Vec::new();
            entry.status = status::DISCONNECTED;
            entry.capability_status = status::DISCONNECTED;
            entry.active_capability_operations = 0;
            entry.capability_batch_failed = false;
            entry.capability_batch_error = String::new();
            entry.last_error = String::new();
            entry.connected_at = None;
            entry.last_checked_at = Some(now());
            entry.updated_at = Some(now());
            (config, generation, session, connect_cancel)
        };
        if let Some(cancel) = connect_cancel {
            let _ = cancel.send(true);
        }
        if let Some(session) = session {
            let error = session.lock().await.close().await;
            if let Some(error) = error {
                let sanitized = sanitize_runtime_error(&error, &config);
                let mut inner = self.state();
                if let Some(entry) = inner.entries.get_mut(&key)
                    && entry.generation == generation
                    && same_config(&entry.config, &config)
                    && entry.session.is_none()
                {
                    entry.status = status::ERROR;
                    entry.capability_status = status::ERROR;
                    entry.last_error = sanitized.clone();
                    entry.last_checked_at = Some(now());
                    entry.updated_at = Some(now());
                }
                return Err(sanitized);
            }
            let mut inner = self.state();
            if let Some(entry) = inner.entries.get_mut(&key)
                && entry.generation == generation
                && same_config(&entry.config, &config)
                && entry.session.is_none()
                && entry.status == status::DISCONNECTED
            {
                entry.last_checked_at = Some(now());
                entry.updated_at = Some(now());
            }
        }
        Ok(())
    }

    /// Go `Snapshot`: one scope's entries, sorted by identifier.
    pub fn snapshot(&self, scope: &str) -> Vec<Snapshot> {
        let scope = normalize_runtime_scope(scope);
        let inner = self.state();
        let mut items: Vec<Snapshot> = inner
            .entries
            .values()
            .filter(|entry| normalize_runtime_scope(&entry.config.runtime_scope) == scope)
            .map(snapshot)
            .collect();
        items.sort_by(|a, b| a.identifier.cmp(&b.identifier));
        items
    }

    /// Go `Descriptor`: the proto descriptor of a connected server for the
    /// enrich injection, with the discovered tools; absent when the server
    /// is not connected.
    pub fn descriptor(
        &self,
        scope: &str,
        identifier: &str,
    ) -> Option<cursor_proto::agent::v1::McpDescriptor> {
        let scope = normalize_runtime_scope(scope);
        let key = runtime_entry_key(&scope, identifier);
        let inner = self.state();
        let entry = inner.entries.get(&key)?;
        if entry.status != status::CONNECTED || entry.session.is_none() {
            return None;
        }
        let config = &entry.config;
        let mut descriptor = cursor_proto::agent::v1::McpDescriptor {
            server_name: crate::mcp_scanner::first_non_empty(&[&config.name, &config.identifier])
                .to_owned(),
            server_identifier: config.identifier.clone(),
            ..Default::default()
        };
        let folder = config.cwd.trim();
        if !folder.is_empty() {
            descriptor.folder_path = Some(folder.to_owned());
        }
        let hint = crate::mcp_scanner::build_use_hint(config);
        if !hint.is_empty() {
            descriptor.server_use_instructions = Some(hint);
        }
        descriptor.tools = entry.tools.clone();
        Some(descriptor)
    }

    /// Go `ResolveScope`: the requested workspace first, then the shared
    /// user scope.
    pub fn resolve_scope(&self, preferred_scope: &str, identifier: &str) -> String {
        let preferred_scope = normalize_runtime_scope(preferred_scope);
        let identifier = identifier.trim();
        if identifier.is_empty() {
            return preferred_scope;
        }
        let inner = self.state();
        let preferred_found = inner
            .entries
            .contains_key(&runtime_entry_key(&preferred_scope, identifier));
        let user_scope = runtime_scope("");
        let user_found = inner
            .entries
            .contains_key(&runtime_entry_key(&user_scope, identifier));
        if preferred_found || preferred_scope == user_scope || !user_found {
            return preferred_scope;
        }
        user_scope
    }

    /// Go `TryAutoConnect`: a silent connect for the enrich hot path —
    /// already connected, cooling down or unknown servers are left alone.
    pub async fn try_auto_connect(&self, scope: &str, identifier: &str) -> Result<(), String> {
        let scope = normalize_runtime_scope(scope);
        let id = identifier.trim().to_lowercase();
        let key = runtime_entry_key(&scope, &id);
        {
            let inner = self.state();
            let Some(entry) = inner.entries.get(&key) else {
                return Ok(());
            };
            if entry.status == status::CONNECTED
                && entry.session.is_some()
                && !entry.tools.is_empty()
            {
                return Ok(());
            }
            if let Some(attempted) = entry.last_connect_attempt_at {
                let elapsed = now() - attempted;
                if elapsed < AUTO_CONNECT_COOLDOWN {
                    return Ok(());
                }
            }
        }
        self.connect(&scope, &id).await
    }

    /// Go `beginCapabilityOperation`, as a loop rather than the Go
    /// recursion: a disconnected server within the reconnect cooldown
    /// gets one lazy reconnect so a brief outage heals itself.
    async fn begin_capability_operation(
        &self,
        scope: &str,
        identifier: &str,
    ) -> Result<(CapabilityOperation, SharedSession), String> {
        let scope = normalize_runtime_scope(scope);
        let id = identifier.trim().to_lowercase();
        let key = runtime_entry_key(&scope, &id);
        loop {
            enum Step {
                Ready(Box<(CapabilityOperation, SharedSession)>),
                Reconnect,
                Failed(String),
            }
            let step = {
                let mut inner = self.state();
                let entry = inner.entries.get_mut(&key);
                match entry {
                    Some(entry) if entry.status == status::CONNECTED && entry.session.is_some() => {
                        let operation = CapabilityOperation {
                            key: key.clone(),
                            generation: entry.generation,
                            config: entry.config.clone(),
                        };
                        if entry.active_capability_operations == 0 {
                            entry.capability_batch_failed = false;
                            entry.capability_batch_error = String::new();
                            entry.last_error = String::new();
                        }
                        entry.active_capability_operations += 1;
                        entry.capability_status = status::CONNECTING;
                        entry.updated_at = Some(now());
                        Step::Ready(Box::new((operation, entry.session.clone().unwrap())))
                    }
                    entry => {
                        let can_reconnect = entry.is_some_and(|entry| {
                            entry
                                .last_connect_attempt_at
                                .is_none_or(|attempted| now() - attempted >= AUTO_CONNECT_COOLDOWN)
                        });
                        if can_reconnect {
                            Step::Reconnect
                        } else {
                            Step::Failed(format!(
                                "mcp server {identifier:?} is not connected in runtime scope {scope:?}"
                            ))
                        }
                    }
                }
            };
            match step {
                Step::Ready(pair) => return Ok(*pair),
                Step::Reconnect => {
                    // Connect manages the entry and the attempt timestamp
                    // itself; its failure just falls through to the next
                    // pass's error.
                    let _ = self.connect(&scope, &id).await;
                }
                Step::Failed(error) => {
                    let mut inner = self.state();
                    if let Some(entry) = inner.entries.get_mut(&key) {
                        entry.capability_status = entry.status;
                        entry.last_error = sanitize_runtime_error(&error, &entry.config.clone());
                        entry.last_checked_at = Some(now());
                        entry.updated_at = Some(now());
                    }
                    return Err(error);
                }
            }
        }
    }

    /// Go `finishCapabilityOperation`: the batch settles when the last
    /// call of it lands — degraded if any failed, connected again if all
    /// went well. Stale operations (replaced entries, other sessions)
    /// count nothing.
    fn finish_capability_operation(&self, operation: &CapabilityOperation, error: Option<&str>) {
        let mut inner = self.state();
        let finished = now();
        let Some(entry) = inner.entries.get_mut(&operation.key) else {
            return;
        };
        if entry.generation != operation.generation
            || !same_config(&entry.config, &operation.config)
            || entry.session.is_none()
            || entry.status != status::CONNECTED
        {
            return;
        }
        if entry.active_capability_operations == 0 {
            return;
        }
        entry.active_capability_operations -= 1;
        entry.last_checked_at = Some(finished);
        entry.updated_at = Some(finished);
        if let Some(error) = error {
            entry.capability_batch_failed = true;
            let sanitized = sanitize_runtime_error(error, &operation.config);
            entry.capability_batch_error =
                append_capability_error(&entry.capability_batch_error, &sanitized);
        }
        if entry.active_capability_operations > 0 {
            entry.capability_status = status::CONNECTING;
            entry.last_error = entry.capability_batch_error.clone();
        } else if entry.capability_batch_failed {
            entry.capability_status = status::DEGRADED;
            entry.last_error = entry.capability_batch_error.clone();
        } else {
            entry.capability_status = status::CONNECTED;
            entry.last_error = String::new();
        }
    }

    /// Go `CallTool`.
    pub async fn call_tool(
        &self,
        scope: &str,
        identifier: &str,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, String> {
        let (operation, session) = self.begin_capability_operation(scope, identifier).await?;
        let call = async {
            let mut session = session.lock().await;
            session.call_tool(name.trim(), arguments).await
        };
        let result = match tokio::time::timeout(OPERATION_TIMEOUT, call).await {
            Ok(result) => result,
            Err(_) => Err("mcp tool call timed out".into()),
        };
        // Go treats a result flagged as an error as a health failure too,
        // while still returning it as the call's answer.
        let is_error = result
            .as_ref()
            .ok()
            .and_then(|value| value.get("isError"))
            .and_then(|flag| flag.as_bool())
            .unwrap_or(false);
        let health_error = match &result {
            Err(error) => Some(error.clone()),
            Ok(_) if is_error => Some("mcp tool call reported an error".into()),
            Ok(_) => None,
        };
        self.finish_capability_operation(&operation, health_error.as_deref());
        result
    }

    /// Go `ListResources`: the pages are followed until the cursor runs
    /// out; a repeated cursor is the server's bug, not a page.
    pub async fn list_resources(
        &self,
        scope: &str,
        identifier: &str,
    ) -> Result<Vec<Value>, String> {
        let (operation, session) = self.begin_capability_operation(scope, identifier).await?;
        let mut resources = Vec::new();
        let mut cursor = String::new();
        let mut seen = std::collections::HashSet::new();
        let outcome: Result<(), String> = async {
            loop {
                let page = tokio::time::timeout(OPERATION_TIMEOUT, async {
                    session.lock().await.list_resources(&cursor).await
                })
                .await;
                let page = match page {
                    Ok(page) => page?,
                    Err(_) => return Err("mcp resources/list timed out".into()),
                };
                resources.extend(page.0);
                let next = page.1.unwrap_or_default().trim().to_owned();
                if next.is_empty() {
                    return Ok(());
                }
                if !seen.insert(next.clone()) {
                    return Err("mcp resources/list returned a repeated cursor".into());
                }
                cursor = next;
            }
        }
        .await;
        self.finish_capability_operation(&operation, outcome.as_ref().err().map(String::as_str));
        outcome.map(|_| resources)
    }

    /// Go `ReadResource`.
    pub async fn read_resource(
        &self,
        scope: &str,
        identifier: &str,
        uri: &str,
    ) -> Result<Value, String> {
        let (operation, session) = self.begin_capability_operation(scope, identifier).await?;
        let read = async {
            let mut session = session.lock().await;
            session.read_resource(uri.trim()).await
        };
        let result = match tokio::time::timeout(OPERATION_TIMEOUT, read).await {
            Ok(result) => result,
            Err(_) => Err("mcp resource read timed out".into()),
        };
        self.finish_capability_operation(&operation, result.as_ref().err().map(String::as_str));
        result
    }

    /// Go `Close`: every session closes, every connect is cancelled, and
    /// the registry comes back empty and open.
    pub fn close(&self) {
        let (sessions, cancels) = {
            let mut inner = self.state();
            if inner.closed {
                return;
            }
            inner.closed = true;
            let now = now();
            let mut sessions: Vec<SharedSession> = Vec::new();
            let mut cancels = Vec::new();
            for entry in inner.entries.values_mut() {
                entry.generation = self.next_generation();
                if let Some(session) = entry.session.take() {
                    sessions.push(session);
                }
                if let Some(cancel) = entry.connect_cancel.take() {
                    cancels.push(cancel);
                }
                entry.tools = Vec::new();
                entry.status = status::DISCONNECTED;
                entry.capability_status = status::DISCONNECTED;
                entry.active_capability_operations = 0;
                entry.capability_batch_failed = false;
                entry.capability_batch_error = String::new();
                entry.last_error = String::new();
                entry.connected_at = None;
                entry.last_checked_at = Some(now);
                entry.updated_at = Some(now);
            }
            (sessions, cancels)
        };
        for cancel in cancels {
            let _ = cancel.send(true);
        }
        for session in sessions {
            close_shared_detached(session);
        }
        let mut inner = self.state();
        inner.entries = HashMap::new();
        inner.closed = false;
    }
}

/// Closing a session nobody waits for (Go `_ = session.Close()` outside
/// the lock): the close runs on the runtime, its outcome forgotten.
fn close_detached(mut session: Box<dyn Session>) {
    tokio::spawn(async move {
        let _ = session.close().await;
    });
}

/// The same for a session the entry shared with capability calls.
fn close_shared_detached(session: SharedSession) {
    tokio::spawn(async move {
        let _ = session.lock().await.close().await;
    });
}

/// The connect future with the timeout and the cancel watch around it:
/// whichever happens first drops the connect future, which is what
/// cancellation is in async Rust.
async fn connect_with_cancel(
    connect: BoxFuture<'static, Result<Connected, String>>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Connected, String> {
    tokio::select! {
        result = tokio::time::timeout(CONNECT_TIMEOUT, connect) => {
            match result {
                Ok(result) => result,
                Err(_) => Err("mcp connect timed out".into()),
            }
        }
        _ = cancel_rx.changed() => Err("mcp connect canceled".into()),
    }
}
