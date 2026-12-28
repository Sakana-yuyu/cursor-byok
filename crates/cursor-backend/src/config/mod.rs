//! User configuration: schema, defaults, normalization and persistence.
//!
//! Port of `internal/backend/server/config`.

mod adapters;
mod delegation;
mod grok_menu;
mod manager;
mod store;
mod types;

use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

pub use adapters::normalize_model_adapters;
pub use grok_menu::grok_menu;
pub use manager::{ConfigManager, adapter_to_channels};
pub use store::Store;
pub use types::*;

use cursor_core::routing;

pub const DEFAULT_BACKEND_LISTEN_ADDR: &str = "127.0.0.1:18090";
pub const DEFAULT_PROXY_LISTEN_ADDR: &str = "127.0.0.1:18080";
pub const DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT: i64 = 90;
pub const DEFAULT_TURN_STALE_TIMEOUT: i64 = 120;
pub const DEFAULT_NATIVE_DELEGATION_PROGRESS_TIMEOUT: i64 = 300;
pub const DEFAULT_LOCAL_RESPONSE_CACHE_TTL_SECONDS: i64 = 30 * 24 * 3600;
pub const DEFAULT_LOCAL_RESPONSE_CACHE_MAX_ENTRIES: i64 = 2048;

/// Hosts mirrored when the user lists none.
pub const DEFAULT_MIRROR_HOSTS: [&str; 3] = [
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
];
/// Cursor's relay hosts, added when protocol fidelity is on.
pub const CURSOR_RELAY_MIRROR_HOSTS: [&str; 3] =
    ["api2.cursor.sh", "api3.cursor.sh", "api4.cursor.sh"];

/// A rejected configuration. `key` is the translation key when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub key: Option<&'static str>,
    pub message: String,
}

impl ConfigError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            key: None,
            message: message.into(),
        }
    }

    pub(crate) fn keyed(key: &'static str, message: impl Into<String>) -> Self {
        Self {
            key: Some(key),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// The configuration written for a new installation.
pub fn default_config() -> Config {
    Config {
        mirror_capture: MirrorCaptureConfig {
            hosts: DEFAULT_MIRROR_HOSTS.map(String::from).to_vec(),
            ..Default::default()
        },
        provider_stream_idle_timeout: DEFAULT_PROVIDER_STREAM_IDLE_TIMEOUT,
        turn_stale_timeout: DEFAULT_TURN_STALE_TIMEOUT,
        native_delegation_progress_timeout: DEFAULT_NATIVE_DELEGATION_PROGRESS_TIMEOUT,
        auto_match_context_window: true,
        backend_listen_addr: DEFAULT_BACKEND_LISTEN_ADDR.into(),
        proxy_listen_addr: DEFAULT_PROXY_LISTEN_ADDR.into(),
        billing_query: BillingQueryConfig { enabled: true },
        routing: RoutingConfig {
            mode: "local".into(),
            grok_build_profile: "account".into(),
            grok_build_mode: "native".into(),
            policy: default_policy(),
            ..Default::default()
        },
        skill_mcp_scan: SkillMcpScanConfig {
            enabled: true,
            ..Default::default()
        },
        delegation: delegation::default_delegation(),
        computer_use: ComputerUseConfig {
            mode: "desktop".into(),
            browser_start_url: "about:blank".into(),
        },
        ..Default::default()
    }
}

fn default_policy() -> RoutingPolicy {
    RoutingPolicy {
        strategy: "manual".into(),
        latency_weight: 25,
        cost_weight: 25,
        reliability_weight: 25,
        balance_weight: 25,
        ..Default::default()
    }
}

/// An invalid policy is replaced by the default one rather than rejected.
fn normalize_policy(policy: &RoutingPolicy) -> RoutingPolicy {
    serde_json::to_value(policy)
        .ok()
        .and_then(|value| routing::normalize_policy(value).ok())
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_else(default_policy)
}

/// Validates a configuration and fills in everything the user left out.
pub fn normalize(input: &Config) -> Result<Config, ConfigError> {
    let mut output = default_config();
    output.log = input.log;
    output.debug_log_max_bytes = input.debug_log_max_bytes;
    output.provider_stream_idle_timeout = at_least(input.provider_stream_idle_timeout, 90, 30);
    output.turn_stale_timeout = at_least(input.turn_stale_timeout, 120, 30);
    output.native_delegation_progress_timeout =
        at_least(input.native_delegation_progress_timeout, 300, 60);
    output.auto_match_context_window = input.auto_match_context_window;
    output.auto_disable_failed_models = input.auto_disable_failed_models;
    output.allow_non_loopback_listen = input.allow_non_loopback_listen;
    output.backend_listen_addr = normalize_listen_addr(
        &input.backend_listen_addr,
        DEFAULT_BACKEND_LISTEN_ADDR,
        "backendListenAddr",
        input.allow_non_loopback_listen,
    )?;
    output.proxy_listen_addr = normalize_listen_addr(
        &input.proxy_listen_addr,
        DEFAULT_PROXY_LISTEN_ADDR,
        "proxyListenAddr",
        input.allow_non_loopback_listen,
    )?;
    output.home_metrics = input.home_metrics.clone();
    output.billing_query = input.billing_query.clone();
    output.external_api = ExternalApiConfig {
        enabled: input.external_api.enabled,
        api_key: input.external_api.api_key.trim().into(),
    };
    output.tab_server.base_url = input.tab_server.base_url.trim().into();
    if output.external_api.enabled && output.external_api.api_key.is_empty() {
        return Err(ConfigError::new("外部 API 启用时 apiKey 不能为空"));
    }

    output.local_response_cache = input.local_response_cache.clone();
    let cache = &mut output.local_response_cache;
    if cache.ttl_seconds <= 0 {
        cache.ttl_seconds = DEFAULT_LOCAL_RESPONSE_CACHE_TTL_SECONDS;
    }
    if cache.max_entries <= 0 {
        cache.max_entries = DEFAULT_LOCAL_RESPONSE_CACHE_MAX_ENTRIES;
    }

    output.mirror_capture = input.mirror_capture.clone();
    output.skill_mcp_scan = input.skill_mcp_scan.clone();
    output.mcp_trust_grants = normalize_mcp_trust_grants(&input.mcp_trust_grants);
    output.last_agent_model_hash = input.last_agent_model_hash.trim().into();
    normalize_routing(&input.routing, &mut output.routing);

    output.computer_use.mode = if lower(&input.computer_use.mode) == "browser" {
        "browser".into()
    } else {
        "desktop".into()
    };
    let start_url = input.computer_use.browser_start_url.trim();
    if !start_url.is_empty() {
        output.computer_use.browser_start_url = start_url.into();
    }

    output.model_adapters = normalize_model_adapters(&input.model_adapters)?;
    output.delegation = delegation::normalize(&input.delegation, &output.model_adapters)?;
    Ok(output)
}

fn normalize_routing(input: &RoutingConfig, output: &mut RoutingConfig) {
    // Unknown modes stay empty in Go and then fall back to local.
    output.mode = if lower(&input.mode) == "upstream" {
        "upstream".into()
    } else {
        "local".into()
    };
    if lower(&input.grok_build_profile) == "local" {
        output.grok_build_profile = "local".into();
    }
    output.grok_build_local_model_id = input.grok_build_local_model_id.trim().into();
    // "Never configured" and "explicitly Auto" must stay distinguishable.
    if output.grok_build_local_model_id.is_empty() {
        output.grok_build_local_auto =
            input.grok_build_local_auto || output.grok_build_profile == "local";
    } else {
        output.grok_build_local_effort = input.grok_build_local_effort.trim().into();
    }
    output.grok_build_model_id = input.grok_build_model_id.trim().into();
    if !output.grok_build_model_id.is_empty() {
        output.grok_build_effort = input.grok_build_effort.trim().into();
    }
    output.grok_build_chat_picker = input.grok_build_chat_picker;
    // Services on the official side are opt-in.
    let mode = lower(&input.grok_build_mode);
    output.grok_build_mode = match mode.as_str() {
        "connected" | "compat" => mode,
        _ => "native".into(),
    };
    output.policy = normalize_policy(&input.policy);
}

pub(crate) fn lower(value: &str) -> String {
    value.trim().to_lowercase()
}

fn at_least(value: i64, fallback: i64, minimum: i64) -> i64 {
    if value <= 0 {
        fallback
    } else {
        value.max(minimum)
    }
}

fn split_host_port(address: &str) -> Option<(&str, &str)> {
    let (host, port) = address.rsplit_once(':')?;
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.strip_suffix(']')?,
        None if host.contains([':', ']']) => return None,
        None => host,
    };
    if host.contains('[') || port.contains(['[', ']']) {
        return None;
    }
    Some((host, port))
}

fn normalize_listen_addr(
    value: &str,
    default: &str,
    field: &str,
    allow_non_loopback: bool,
) -> Result<String, ConfigError> {
    let address = match value.trim() {
        "" => default,
        trimmed => trimmed,
    };
    let (host, port) = split_host_port(address)
        .ok_or_else(|| ConfigError::new(format!("{field} 必须是 host:port 格式")))?;
    let host = host.trim();
    if host.is_empty() {
        return Err(ConfigError::new(format!("{field} host 不能为空")));
    }
    let port = port
        .parse::<i64>()
        .ok()
        .filter(|port| (1..=65535).contains(port))
        .ok_or_else(|| ConfigError::new(format!("{field} port 必须在 1-65535 之间")))?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback());
    if !allow_non_loopback && !loopback {
        return Err(ConfigError::new(format!(
            "{field} 仅允许环回地址（127.0.0.1 或 ::1）；绑定非环回地址需设置 allowNonLoopbackListen: true"
        )));
    }
    Ok(if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    })
}

/// Lexically resolves `.` and `..`, like Go's `filepath.Clean`.
fn clean_path(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

fn normalize_workspace_scope(value: &str) -> Option<String> {
    let value = value.trim();
    let prefix = value.get(..10)?;
    if !prefix.eq_ignore_ascii_case("workspace:") {
        return None;
    }
    let raw = value[10..].trim();
    if raw.is_empty() {
        return None;
    }
    let absolute = std::path::absolute(raw).unwrap_or_else(|_| PathBuf::from(raw));
    let mut path = clean_path(&absolute).to_string_lossy().into_owned();
    if cfg!(windows) {
        path = path.replace('\\', "/").to_lowercase();
    }
    Some(format!("workspace:{path}"))
}

fn valid_fingerprint(value: &str) -> bool {
    value
        .strip_prefix("mcp-trust-v1:sha256:")
        .is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn normalize_mcp_trust_grants(input: &[McpTrustRecord]) -> Vec<McpTrustRecord> {
    let mut unique = std::collections::BTreeMap::new();
    for grant in input {
        let Some(scope) = normalize_workspace_scope(&grant.runtime_scope) else {
            continue;
        };
        let identifier = lower(&grant.identifier);
        let fingerprint = lower(&grant.fingerprint);
        if identifier.is_empty() || !valid_fingerprint(&fingerprint) {
            continue;
        }
        unique.insert(
            (scope.clone(), identifier.clone(), fingerprint.clone()),
            McpTrustRecord {
                runtime_scope: scope,
                identifier,
                fingerprint,
            },
        );
    }
    unique.into_values().collect()
}

/// The hosts mirror capture applies to: lower-cased and deduplicated.
pub fn mirror_capture_hosts(mirror: &MirrorCaptureConfig) -> Vec<String> {
    let mut hosts: Vec<&str> = mirror.hosts.iter().map(String::as_str).collect();
    if hosts.is_empty() {
        hosts = DEFAULT_MIRROR_HOSTS.to_vec();
    }
    if mirror.protocol_fidelity {
        hosts.extend(CURSOR_RELAY_MIRROR_HOSTS);
    }
    let mut resolved = Vec::<String>::new();
    for host in hosts {
        let host = lower(host);
        if !host.is_empty() && !resolved.contains(&host) {
            resolved.push(host);
        }
    }
    resolved
}
