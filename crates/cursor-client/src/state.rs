//! Desktop client service & bridge state types (Go `internal/client` + `internal/bridge`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyState {
    pub service_running: bool,
    pub backend_running: bool,
    pub proxy_running: bool,
    pub service_last_error: String,
    pub service_listen_addr: String,
    pub backend_listen_addr: String,
    pub proxy_listen_addr: String,
    pub config_backend_listen_addr: String,
    pub config_proxy_listen_addr: String,
    pub cursor_settings_applied: bool,
    pub grok_build_detected: bool,
    pub cursor_version: String,
    pub net_proxy_source: String,
    pub net_proxy_active: bool,
    pub net_proxy_using_system: bool,
    pub net_proxy_using_env: bool,
    pub net_proxy_http: String,
    pub net_proxy_https: String,
    pub net_proxy_pac_ignored: bool,
    pub net_proxy_description: String,
    pub ca_incomplete: bool,
    pub ca_error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSettings {
    pub close_action: String,
    pub minimize_to_tray: bool,
    pub locale: String,
    pub theme: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelAdapterTestResult {
    #[serde(rename = "adapterID")]
    pub adapter_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    pub status: String,
    pub error: String,
    #[serde(skip)]
    pub http_status: u16,
    #[serde(rename = "firstResponseMS")]
    pub first_response_ms: u64,
    #[serde(rename = "firstTextTokenMS")]
    pub first_text_token_ms: u64,
    #[serde(rename = "totalDurationMS")]
    pub total_duration_ms: u64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub tokens_per_second: f64,
    pub visible_tokens_per_second: f64,
    pub tested_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CARepairStatus {
    pub healthy: bool,
    pub incomplete: bool,
    pub repaired: bool,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FooterAuthorInfo {
    pub name: String,
    pub homepage: String,
    pub version: String,
}
