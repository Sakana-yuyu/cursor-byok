//! Real business operations for `ClientService`: model catalog fetching,
//! context-window auto-matching, adapter diagnostics & auto-fixes, provider
//! balance queries, delegation executor probing, and routing previews.

use std::collections::HashSet;
use std::process::Command;
use std::time::Duration;

use cursor_backend::config::{Config, ModelAdapterConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub owned_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterDiagnostic {
    pub adapter_id: String,
    pub display_name: String,
    pub severity: String,
    pub code: String,
    pub message: String,
    pub fixable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBalanceResult {
    pub adapter_id: String,
    pub supported: bool,
    pub ok: bool,
    pub balance: Option<f64>,
    pub currency: String,
    pub raw_field: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutorProbeSnapshot {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    pub enabled: bool,
    pub available: bool,
    pub executable: String,
    pub version: String,
    pub error: String,
}

/// Fetches the upstream `/models` catalog from a provider endpoint.
pub async fn fetch_model_catalog(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    kind: &str,
) -> Result<Vec<CatalogModel>, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("base URL is required".into());
    }
    let url = if base.ends_with("/models") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/models")
    } else {
        format!("{base}/v1/models")
    };
    let mut req = http.get(&url).timeout(Duration::from_secs(20));
    let key = api_key.trim();
    if !key.is_empty() {
        if kind.eq_ignore_ascii_case("anthropic") {
            req = req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        } else {
            req = req.header("authorization", format!("Bearer {key}"));
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("fetch catalog failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("catalog endpoint returned HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let json_val: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    let list = json_val
        .get("data")
        .or_else(|| json_val.get("models"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in list {
        let id = item
            .get("id")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = item
            .get("display_name")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let owned_by = item
            .get("owned_by")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        out.push(CatalogModel { id, name, owned_by });
    }
    Ok(out)
}

/// Fills missing or zero `context_window_tokens` on adapters using known model heuristics.
pub fn auto_match_context_windows(cfg: &mut Config) -> usize {
    let mut updated = 0;
    for adapter in &mut cfg.model_adapters {
        if adapter.context_window_tokens > 0 {
            continue;
        }
        let lower = adapter.model_id.trim().to_ascii_lowercase();
        let guessed = if lower.contains("gemini-2.5") || lower.contains("gemini-1.5-pro") {
            1_000_000
        } else if lower.contains("claude") || lower.contains("sonnet") || lower.contains("opus") {
            200_000
        } else if lower.contains("gpt-5") || lower.contains("gpt-4.1") {
            400_000
        } else {
            128_000
        };
        adapter.context_window_tokens = guessed;
        updated += 1;
    }
    updated
}

/// Runs static configuration diagnostics across all configured model adapters.
pub fn diagnose_model_adapters(cfg: &Config) -> Vec<AdapterDiagnostic> {
    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();
    for adapter in &cfg.model_adapters {
        let id = adapter.id.trim().to_string();
        let name = if adapter.display_name.trim().is_empty() {
            adapter.model_id.clone()
        } else {
            adapter.display_name.clone()
        };
        if !seen_ids.insert(id.clone()) {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "error".into(),
                code: "duplicate_id".into(),
                message: format!("重复的模型适配器 ID: {id}"),
                fixable: false,
            });
        }
        if adapter.base_url.trim().is_empty() {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "error".into(),
                code: "missing_base_url".into(),
                message: "缺少 Base URL".into(),
                fixable: false,
            });
        } else if !adapter.base_url.trim().starts_with("http://")
            && !adapter.base_url.trim().starts_with("https://")
        {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "warning".into(),
                code: "invalid_base_url_scheme".into(),
                message: "Base URL 应以 http:// 或 https:// 开头".into(),
                fixable: true,
            });
        }
        if adapter.model_id.trim().is_empty() {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "error".into(),
                code: "missing_model_id".into(),
                message: "缺少 Model ID".into(),
                fixable: false,
            });
        }
        if adapter.api_key.trim().is_empty() && adapter.api_keys.is_empty() {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "warning".into(),
                code: "missing_api_key".into(),
                message: "未配置 API Key".into(),
                fixable: false,
            });
        }
        if adapter.context_window_tokens <= 0 {
            items.push(AdapterDiagnostic {
                adapter_id: id.clone(),
                display_name: name.clone(),
                severity: "info".into(),
                code: "missing_context_window".into(),
                message: "未设置上下文窗口上限，可自动匹配".into(),
                fixable: true,
            });
        }
    }
    items
}

/// Applies safe automatic diagnostic fixes to `cfg`.
pub fn apply_diagnostic_fixes(cfg: &mut Config) -> usize {
    let mut fixed = auto_match_context_windows(cfg);
    for adapter in &mut cfg.model_adapters {
        let trimmed = adapter.base_url.trim().to_string();
        if !trimmed.is_empty()
            && !trimmed.starts_with("http://")
            && !trimmed.starts_with("https://")
        {
            adapter.base_url = format!("https://{trimmed}");
            fixed += 1;
        }
    }
    fixed
}

/// Queries live balance from an adapter's configured balance endpoint.
pub async fn query_provider_balance(
    http: &reqwest::Client,
    adapter: &ModelAdapterConfig,
) -> ProviderBalanceResult {
    let url = adapter.balance_query_url.trim();
    if url.is_empty() {
        return ProviderBalanceResult {
            adapter_id: adapter.id.clone(),
            supported: false,
            ok: false,
            balance: None,
            currency: "USD".into(),
            raw_field: String::new(),
            error: "未配置余额查询地址".into(),
        };
    }
    let mut req = http.get(url).timeout(Duration::from_secs(15));
    let token = if !adapter.balance_access_token.trim().is_empty() {
        adapter.balance_access_token.trim()
    } else {
        adapter.api_key.trim()
    };
    if !token.is_empty() {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    if !adapter.balance_user_id.trim().is_empty() {
        req = req.header("new-api-user", adapter.balance_user_id.trim());
    }
    for (k, v) in &adapter.balance_query_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let bytes = resp.bytes().await.unwrap_or_default();
            let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let field = if adapter.balance_query_field.trim().is_empty() {
                "data.quota"
            } else {
                adapter.balance_query_field.trim()
            };
            let extracted = extract_dot_number(&val, field)
                .or_else(|| extract_dot_number(&val, "total_available"))
                .or_else(|| extract_dot_number(&val, "balance"));
            ProviderBalanceResult {
                adapter_id: adapter.id.clone(),
                supported: true,
                ok: extracted.is_some(),
                balance: extracted,
                currency: "USD".into(),
                raw_field: field.to_string(),
                error: if extracted.is_some() {
                    String::new()
                } else {
                    format!("响应中未找到余额字段 {field}")
                },
            }
        }
        Ok(resp) => ProviderBalanceResult {
            adapter_id: adapter.id.clone(),
            supported: true,
            ok: false,
            balance: None,
            currency: "USD".into(),
            raw_field: adapter.balance_query_field.clone(),
            error: format!("HTTP {}", resp.status().as_u16()),
        },
        Err(err) => ProviderBalanceResult {
            adapter_id: adapter.id.clone(),
            supported: true,
            ok: false,
            balance: None,
            currency: "USD".into(),
            raw_field: adapter.balance_query_field.clone(),
            error: err.to_string(),
        },
    }
}

fn extract_dot_number(val: &Value, path: &str) -> Option<f64> {
    let mut cur = val;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    cur.as_f64()
        .or_else(|| cur.as_str().and_then(|s| s.parse::<f64>().ok()))
}

/// Probes built-in and custom CLI delegation executors on the current host.
pub fn probe_delegation_executors(cfg: &Config) -> Vec<ExecutorProbeSnapshot> {
    let defaults = [
        ("claude-code", "builtin", "Claude Code", "claude"),
        ("codex-cli", "builtin", "Codex CLI", "codex"),
        ("gemini-cli", "builtin", "Gemini CLI", "gemini"),
        ("kiro-cli", "builtin", "Kiro CLI", "kiro"),
        ("cursor", "builtin", "Cursor", "cursor"),
    ];
    let mut snapshots = Vec::new();
    for (id, kind, display, default_bin) in defaults {
        let configured = cfg.delegation.executors.iter().find(|e| e.id == id);
        let enabled = configured.map(|e| e.enabled).unwrap_or(false);
        let exe = configured
            .map(|e| e.executable.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_bin)
            .to_string();
        let (available, version, error) = probe_binary(&exe);
        snapshots.push(ExecutorProbeSnapshot {
            id: id.to_string(),
            kind: kind.to_string(),
            display_name: display.to_string(),
            enabled,
            available,
            executable: exe,
            version,
            error,
        });
    }
    for custom in cfg
        .delegation
        .executors
        .iter()
        .filter(|e| e.kind == "custom")
    {
        let exe = custom.executable.trim().to_string();
        let (available, version, error) = if exe.is_empty() {
            (false, String::new(), "executable not configured".into())
        } else {
            probe_binary(&exe)
        };
        snapshots.push(ExecutorProbeSnapshot {
            id: custom.id.clone(),
            kind: custom.kind.clone(),
            display_name: custom.display_name.clone(),
            enabled: custom.enabled,
            available,
            executable: exe,
            version,
            error,
        });
    }
    snapshots
}

fn probe_binary(exe: &str) -> (bool, String, String) {
    match Command::new(exe).arg("--version").output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            (true, line, String::new())
        }
        Ok(out) => (
            false,
            String::new(),
            format!("exit {}", out.status.code().unwrap_or(-1)),
        ),
        Err(err) => (false, String::new(), err.to_string()),
    }
}

/// Evaluates candidate channels for a routing preview request.
pub fn preview_routing_decision(cfg: &Config, model_id: &str) -> Value {
    let wanted = model_id.trim();
    let candidates: Vec<Value> = cfg
        .model_adapters
        .iter()
        .filter(|a| !a.disabled)
        .filter(|a| {
            wanted.is_empty()
                || a.id.eq_ignore_ascii_case(wanted)
                || a.display_name.eq_ignore_ascii_case(wanted)
                || a.model_id.eq_ignore_ascii_case(wanted)
        })
        .enumerate()
        .map(|(rank, a)| {
            json!({
                "rank": rank + 1,
                "adapterId": a.id,
                "displayName": a.display_name,
                "modelId": a.model_id,
                "provider": a.kind,
                "strategy": cfg.routing.policy.strategy,
            })
        })
        .collect();
    json!({
        "policyEnabled": cfg.routing.policy.enabled,
        "strategy": cfg.routing.policy.strategy,
        "candidates": candidates,
    })
}
