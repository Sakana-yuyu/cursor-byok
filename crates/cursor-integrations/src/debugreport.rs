//! Sanitized diagnostic debug report builder (Go `internal/debugreport`).

use std::path::Path;

use cursor_backend::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cursorcapabilities::{self, CursorCapabilities};
use crate::historymetrics::{self, HomeMetricsSummary};
use crate::terminalenv::{self, TerminalEnvironmentStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugReport {
    pub app_version: String,
    pub os: String,
    pub arch: String,
    pub cursor: CursorCapabilities,
    pub terminal: TerminalEnvironmentStatus,
    pub metrics: HomeMetricsSummary,
    pub config_summary: Value,
}

/// Builds a secret-free diagnostic report safe to attach to GitHub issues.
pub fn build_report(app_version: &str, cfg: &Config, usage_path: &Path) -> DebugReport {
    let config_summary = json!({
        "backendListenAddr": cfg.backend_listen_addr,
        "proxyListenAddr": cfg.proxy_listen_addr,
        "routingMode": cfg.routing.mode,
        "routingPolicyEnabled": cfg.routing.policy.enabled,
        "routingStrategy": cfg.routing.policy.strategy,
        "grokBuildMode": cfg.routing.grok_build_mode,
        "grokBuildProfile": cfg.routing.grok_build_profile,
        "adapterCount": cfg.model_adapters.len(),
        "delegationEnabled": cfg.delegation.enabled,
        "mirrorCaptureEnabled": cfg.mirror_capture.enabled,
    });
    DebugReport {
        app_version: app_version.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cursor: cursorcapabilities::scan(),
        terminal: terminalenv::probe_status(),
        metrics: historymetrics::load_home_metrics_summary(
            usage_path,
            cfg.home_metrics.include_cache_write_in_hit_rate,
        ),
        config_summary,
    }
}
