//! The delegation executor registry (Go `executorRegistry` in
//! `executor_registry.go`, with the shared types of `executor.go`):
//! which outside executors exist, whether they are ready to run, what they
//! can do, and how failures cool them down.
//!
//! Go threads the attempt publishing and the failure classification through
//! the error chain and context values. In Rust both cross as explicit data:
//! the classification rides on the task result, and the attempt publisher
//! is constructor-injected where the executor is built.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::supervisor_coordinator::BoxFuture;

pub const DEFAULT_PROBE_CACHE_TTL: Duration = Duration::from_secs(30);
pub const DEFAULT_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

pub mod capability {
    pub const READ_WORKSPACE: &str = "read_workspace";
    pub const WRITE_WORKSPACE: &str = "write_workspace";
    pub const SHELL: &str = "shell";
    pub const NETWORK: &str = "network";
    pub const MCP: &str = "mcp";
    pub const VISION: &str = "vision";
}

pub mod probe_state {
    pub const UNKNOWN: &str = "unknown";
    pub const READY: &str = "ready";
    pub const NOT_INSTALLED: &str = "not_installed";
    pub const INCOMPATIBLE: &str = "incompatible";
    pub const ACTION_REQUIRED: &str = "action_required";
    pub const UNHEALTHY: &str = "unhealthy";
}

pub mod auth_state {
    pub const UNKNOWN: &str = "unknown";
    pub const READY: &str = "ready";
    pub const REQUIRED: &str = "required";
}

pub mod failure_class {
    pub const SWITCHABLE: &str = "switchable";
    pub const USER_ACTION_REQUIRED: &str = "user_action_required";
    pub const TERMINAL: &str = "terminal";
}

pub mod attempt_status {
    pub const RUNNING: &str = "running";
    pub const COMPLETED: &str = "completed";
    pub const FAILED: &str = "failed";
    pub const CANCELED: &str = "canceled";
    pub const TIMED_OUT: &str = "timed_out";
}

/// Go `ExecutorMetadataIDKey`.
pub const METADATA_ID_KEY: &str = "executor_id";
/// Go `ExecutorMetadataPreviousOutputKey`.
pub const METADATA_PREVIOUS_OUTPUT_KEY: &str = "executor_previous_output";

/// What probing an executor found (Go `ExecutorProbeResult`).
#[derive(Clone, Debug, Default)]
pub struct ProbeResult {
    pub state: String,
    pub executable_path: String,
    pub version: String,
    pub installed: bool,
    pub editor_available: bool,
    pub agent_execution_available: bool,
    pub auth_state: String,
    pub capabilities: Vec<String>,
    pub diagnostic_code: String,
    pub diagnostic_text: String,
    pub probed_at: Option<SystemTime>,
}

/// One attempt of a worker run (Go `ExecutorAttemptSnapshot`).
#[derive(Clone, Debug, Default)]
pub struct AttemptSnapshot {
    pub executor_id: String,
    pub attempt: usize,
    pub status: String,
    pub started_at: Option<SystemTime>,
    pub finished_at: Option<SystemTime>,
    pub failure_class: String,
    pub retry_safe: bool,
    pub diagnostic_code: String,
    pub error: String,
}

/// What probing an executor is, and what running one is.
pub type Probe = Arc<dyn Fn() -> BoxFuture<'static, (ProbeResult, Option<String>)> + Send + Sync>;
pub type Execute = Arc<
    dyn Fn(
            crate::delegation_scheduler::Cancel,
            crate::delegation_scheduler::Request<crate::supervisor_aggregate::WorkerRequest>,
        ) -> BoxFuture<'static, crate::delegation_scheduler::TaskResult>
        + Send
        + Sync,
>;

/// A registration as it is handed in (Go `ExecutorRegistration`).
#[derive(Clone)]
pub struct Registration {
    pub id: String,
    pub display_name: String,
    pub install_url: String,
    pub enabled: bool,
    pub priority: i64,
    pub capabilities: Vec<String>,
    pub probe: Probe,
    pub execute: Execute,
}

/// How the registry sees one executor (Go `ExecutorSnapshot`).
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub id: String,
    pub display_name: String,
    pub install_url: String,
    pub enabled: bool,
    pub priority: i64,
    pub capabilities: Vec<String>,
    pub probe: ProbeResult,
    pub cooldown_until: Option<SystemTime>,
    pub failure_class: String,
    pub failure_code: String,
}

type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

struct Entry {
    registration: Registration,
    probe: ProbeResult,
    probe_err: Option<String>,
    has_probe: bool,
    /// Held while a probe runs; concurrent probes queue behind it and find
    /// the fresh answer in the cache, which is what Go's in-flight channel
    /// dedup comes to.
    probing: Arc<tokio::sync::Mutex<()>>,
    cooldown_until: Option<SystemTime>,
    failure_class: String,
    failure_code: String,
}

struct Inner {
    entries: Mutex<HashMap<String, Arc<Mutex<Entry>>>>,
    probe_cache_ttl: Duration,
    failure_cooldown: Duration,
    now: Clock,
}

/// The registry. Cloneable — every clone shares the entries.
#[derive(Clone)]
pub struct Registry {
    inner: Arc<Inner>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new(DEFAULT_PROBE_CACHE_TTL, DEFAULT_FAILURE_COOLDOWN)
    }
}

impl Registry {
    pub fn new(probe_cache_ttl: Duration, failure_cooldown: Duration) -> Self {
        Self::with_clock(probe_cache_ttl, failure_cooldown, Arc::new(SystemTime::now))
    }

    pub fn with_clock(probe_cache_ttl: Duration, failure_cooldown: Duration, now: Clock) -> Self {
        let probe_cache_ttl = if probe_cache_ttl.is_zero() {
            DEFAULT_PROBE_CACHE_TTL
        } else {
            probe_cache_ttl
        };
        let failure_cooldown = if failure_cooldown.is_zero() {
            DEFAULT_FAILURE_COOLDOWN
        } else {
            failure_cooldown
        };
        Registry {
            inner: Arc::new(Inner {
                entries: Mutex::new(HashMap::new()),
                probe_cache_ttl,
                failure_cooldown,
                now,
            }),
        }
    }

    fn now(&self) -> SystemTime {
        (self.inner.now)()
    }

    /// Whether an id is fit to register (Go `validExecutorID`).
    fn valid_id(id: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        id.chars().enumerate().all(|(index, char)| {
            let valid = char.is_ascii_lowercase()
                || char.is_ascii_digit()
                || char == '-'
                || char == '_'
                || char == '.';
            valid && !(index == 0 && matches!(char, '-' | '_' | '.'))
        })
    }

    fn normalize(mut registration: Registration) -> Result<Registration, String> {
        registration.id = registration.id.trim().to_owned();
        if !Self::valid_id(&registration.id) {
            return Err(format!("executor id {:?} is invalid", registration.id));
        }
        registration.display_name = registration.display_name.trim().to_owned();
        if registration.display_name.is_empty() {
            registration.display_name = registration.id.clone();
        }
        registration.install_url = registration.install_url.trim().to_owned();
        registration.capabilities = normalize_capabilities(registration.capabilities);
        Ok(registration)
    }

    /// Go `Register`: a second registration of the same id is an error.
    pub fn register(&self, registration: Registration) -> Result<(), String> {
        let registration = Self::normalize(registration)?;
        let mut entries = self.inner.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.contains_key(&registration.id) {
            return Err(format!(
                "executor {:?} is already registered",
                registration.id
            ));
        }
        entries.insert(
            registration.id.clone(),
            Arc::new(Mutex::new(Entry {
                registration,
                probe: ProbeResult::default(),
                probe_err: None,
                has_probe: false,
                probing: Arc::new(tokio::sync::Mutex::new(())),
                cooldown_until: None,
                failure_class: String::new(),
                failure_code: String::new(),
            })),
        );
        Ok(())
    }

    /// Go `Unregister`.
    pub fn unregister(&self, id: &str) -> bool {
        self.inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id.trim())
            .is_some()
    }

    fn entry(&self, id: &str) -> Result<Arc<Mutex<Entry>>, String> {
        self.inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id.trim())
            .cloned()
            .ok_or_else(|| format!("executor {:?} is not registered", id.trim()))
    }

    /// Go `Probe`, with the probe-cache TTL and the in-flight dedup. The
    /// probe mutex serializes concurrent probes; one that waited finds the
    /// fresh answer in the cache rather than probing again, unless forced.
    pub async fn probe(&self, id: &str, force: bool) -> (ProbeResult, Option<String>) {
        let entry = match self.entry(id) {
            Ok(entry) => entry,
            Err(error) => return (ProbeResult::default(), Some(error)),
        };
        let probing = entry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .probing
            .clone();
        let _guard = probing.lock().await;
        let now = self.now();
        {
            let locked = entry.lock().unwrap_or_else(|e| e.into_inner());
            if !force
                && locked.has_probe
                && locked.probe.probed_at.is_some_and(|probed| {
                    now.duration_since(probed).unwrap_or_default() < self.inner.probe_cache_ttl
                })
            {
                return (locked.probe.clone(), locked.probe_err.clone());
            }
        }
        let probe = entry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registration
            .probe
            .clone();
        let fallback_capabilities = entry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registration
            .capabilities
            .clone();
        let (result, error) = probe().await;
        let result =
            normalize_probe_result(result, &fallback_capabilities, self.now(), error.is_some());
        let mut locked = entry.lock().unwrap_or_else(|e| e.into_inner());
        locked.probe = result.clone();
        locked.probe_err = error.clone();
        locked.has_probe = true;
        (result, error)
    }

    /// Go `Snapshot`.
    pub fn snapshot(&self, id: &str) -> Option<Snapshot> {
        let entry = self.entry(id).ok()?;
        Some(snapshot_of(
            &entry.lock().unwrap_or_else(|e| e.into_inner()),
        ))
    }

    /// Go `Snapshots`, priority then id.
    pub fn snapshots(&self) -> Vec<Snapshot> {
        let entries: Vec<Arc<Mutex<Entry>>> = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let mut items: Vec<Snapshot> = entries
            .iter()
            .map(|entry| snapshot_of(&entry.lock().unwrap_or_else(|e| e.into_inner())))
            .collect();
        sort_snapshots(&mut items);
        items
    }

    /// Go `Eligible`: enabled, probed ready, not cooling down, capable. The
    /// snapshot answers the probe-readiness half: one never probed reads
    /// `unknown` there, which is not ready.
    pub fn eligible(&self, required: &[String]) -> Vec<Snapshot> {
        let required = normalize_capabilities(required.to_vec());
        let now = self.now();
        self.snapshots()
            .into_iter()
            .filter(|snapshot| {
                snapshot.enabled
                    && snapshot.probe.state == probe_state::READY
                    && !snapshot.cooldown_until.is_some_and(|until| until > now)
                    && capabilities_contain(&snapshot.capabilities, &required)
            })
            .collect()
    }

    /// Go `Candidates`: the eligible plus the not-yet-probed whose static
    /// capabilities fit — a freshly saved configuration takes part in the
    /// first task without waiting for a manual refresh. The caller must
    /// probe an unknown candidate before running it.
    pub fn candidates(&self, required: &[String]) -> Vec<Snapshot> {
        let required = normalize_capabilities(required.to_vec());
        let now = self.now();
        self.snapshots()
            .into_iter()
            .filter(|snapshot| {
                if !snapshot.enabled || snapshot.cooldown_until.is_some_and(|until| until > now) {
                    return false;
                }
                if snapshot.probe.state != probe_state::READY
                    && snapshot.probe.state != probe_state::UNKNOWN
                {
                    return false;
                }
                capabilities_contain(&snapshot.capabilities, &required)
            })
            .collect()
    }

    /// Go `RecordFailure`: a switchable failure cools the executor down;
    /// anything else leaves it available, because it would fail every
    /// worker the same way rather than flap.
    pub fn record_failure(&self, id: &str, class: &str, retry_safe: bool, code: &str) {
        let _ = retry_safe;
        let Ok(entry) = self.entry(id) else { return };
        let mut locked = entry.lock().unwrap_or_else(|e| e.into_inner());
        locked.failure_class = class.to_owned();
        locked.failure_code = code.trim().to_owned();
        locked.cooldown_until = if class == failure_class::SWITCHABLE {
            Some(self.now() + self.inner.failure_cooldown)
        } else {
            None
        };
    }

    /// Go `RecordSuccess`.
    pub fn record_success(&self, id: &str) {
        let Ok(entry) = self.entry(id) else { return };
        let mut locked = entry.lock().unwrap_or_else(|e| e.into_inner());
        locked.cooldown_until = None;
        locked.failure_class = String::new();
        locked.failure_code = String::new();
    }

    /// Go `Executor`: the registered execute wrapped with the attempt
    /// bookkeeping — attempts published, failures recorded, the executor id
    /// and the attempt trail stamped onto the result.
    pub fn executor(&self, id: &str) -> Result<Execute, String> {
        let entry = self.entry(id)?;
        let execute = entry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registration
            .execute
            .clone();
        let registry = self.clone();
        let id = id.trim().to_owned();
        Ok(Arc::new(move |cancel, request| {
            let execute = execute.clone();
            let registry = registry.clone();
            let id = id.clone();
            Box::pin(async move {
                let started_at = registry.now();
                let cancellation = cancel.clone();
                let result = execute(cancel, request).await;
                let finished_at = registry.now();
                let mut attempt = AttemptSnapshot {
                    executor_id: id.clone(),
                    attempt: result.attempts.len() + 1,
                    status: attempt_status::COMPLETED.into(),
                    started_at: Some(started_at),
                    finished_at: Some(finished_at),
                    ..Default::default()
                };
                let mut result = result;
                if let Some(error) = result.error.clone() {
                    // Go `executorAttemptStatusForError`: a cancellation of
                    // the context reads differently from a failure. The
                    // deadline half has no Rust counterpart yet — worker
                    // timeouts are the scheduler's, enforced outside.
                    attempt.status = if cancellation.is_cancelled() {
                        attempt_status::CANCELED.into()
                    } else {
                        attempt_status::FAILED.into()
                    };
                    attempt.failure_class = result.failure_class.clone();
                    attempt.retry_safe = result.retry_safe;
                    attempt.diagnostic_code = result.error_code.clone();
                    attempt.error = error;
                    registry.record_failure(
                        &id,
                        &result.failure_class,
                        result.retry_safe,
                        &result.error_code,
                    );
                } else {
                    registry.record_success(&id);
                }
                result.executor_id = id.clone();
                result.attempts.push(attempt);
                result
                    .metadata
                    .insert(METADATA_ID_KEY.to_owned(), id.clone());
                result
            }) as BoxFuture<'static, crate::delegation_scheduler::TaskResult>
        }))
    }
}

/// Capabilities in canonical order without blanks or repeats (Go
/// `normalizeExecutorCapabilities`).
pub fn normalize_capabilities(capabilities: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut result: Vec<String> = capabilities
        .into_iter()
        .map(|capability| capability.trim().to_owned())
        .filter(|capability| !capability.is_empty() && seen.insert(capability.clone()))
        .collect();
    result.sort();
    result
}

/// Whether `available` covers everything `required` asks (Go
/// `executorCapabilitiesContain`).
pub fn capabilities_contain(available: &[String], required: &[String]) -> bool {
    required
        .iter()
        .all(|capability| available.contains(capability))
}

/// Go `normalizeExecutorProbeResult`: an empty state means ready when the
/// probe did not fail, empty capabilities fall back to the registration's,
/// and a ready probe is installed and authed unless told otherwise.
pub fn normalize_probe_result(
    mut result: ProbeResult,
    fallback_capabilities: &[String],
    probed_at: SystemTime,
    probe_failed: bool,
) -> ProbeResult {
    if result.state.is_empty() {
        result.state = if probe_failed {
            probe_state::UNHEALTHY.into()
        } else {
            probe_state::READY.into()
        };
    }
    if result.capabilities.is_empty() {
        result.capabilities = fallback_capabilities.to_vec();
    }
    result.capabilities = normalize_capabilities(result.capabilities);
    result.executable_path = result.executable_path.trim().to_owned();
    result.version = result.version.trim().to_owned();
    result.diagnostic_code = result.diagnostic_code.trim().to_owned();
    result.diagnostic_text = result.diagnostic_text.trim().to_owned();
    result.probed_at = Some(probed_at);
    if result.state == probe_state::READY {
        result.installed = true;
        if result.auth_state.is_empty() {
            result.auth_state = auth_state::READY.into();
        }
    } else if result.auth_state.is_empty() {
        result.auth_state = auth_state::UNKNOWN.into();
    }
    result
}

fn snapshot_of(entry: &Entry) -> Snapshot {
    let mut probe = entry.probe.clone();
    if !entry.has_probe {
        probe.state = probe_state::UNKNOWN.into();
    }
    let capabilities = if !entry.probe.capabilities.is_empty() {
        entry.probe.capabilities.clone()
    } else {
        entry.registration.capabilities.clone()
    };
    Snapshot {
        id: entry.registration.id.clone(),
        display_name: entry.registration.display_name.clone(),
        install_url: entry.registration.install_url.clone(),
        enabled: entry.registration.enabled,
        priority: entry.registration.priority,
        capabilities,
        probe,
        cooldown_until: entry.cooldown_until,
        failure_class: entry.failure_class.clone(),
        failure_code: entry.failure_code.clone(),
    }
}

fn sort_snapshots(items: &mut [Snapshot]) {
    items.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
}
