//! Full usage metrics queries over `usage.json` (Go `internal/historymetrics`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cursor_backend::usage_store::{Event as UsageEvent, KIND_PROVIDER};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize)]
pub struct UsageFile {
    #[serde(default)]
    pub events: Vec<UsageEvent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeMetricsSummary {
    pub turns_total: i64,
    pub total_requests: i64,
    pub successful_requests: i64,
    pub failed_requests: i64,
    pub request_tokens_total: i64,
    pub prompt_tokens_total: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_hit_rate: f64,
    pub include_cache_write_in_hit_rate: bool,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenBucket {
    pub date: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSpendItem {
    pub provider: String,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub spend_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestMetricRow {
    pub event_id: String,
    pub timestamp: String,
    pub status: String,
    pub model: String,
    pub provider: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub error_code: String,
    pub degraded: bool,
}

pub fn load_usage_file(path: &Path) -> UsageFile {
    let Ok(bytes) = fs::read(path) else {
        return UsageFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn load_home_metrics_summary(
    usage_path: &Path,
    include_cache_write_in_hit_rate: bool,
) -> HomeMetricsSummary {
    let file = load_usage_file(usage_path);
    let mut summary = HomeMetricsSummary {
        include_cache_write_in_hit_rate,
        ..Default::default()
    };
    for ev in &file.events {
        if ev.kind == KIND_PROVIDER {
            summary.total_requests += 1;
            if ev.status.eq_ignore_ascii_case("completed") || ev.status.is_empty() {
                summary.successful_requests += 1;
            } else {
                summary.failed_requests += 1;
            }
            summary.input_tokens += ev.input_tokens;
            summary.output_tokens += ev.output_tokens;
            summary.cache_read_tokens += ev.cache_read_tokens;
            summary.cache_write_tokens += ev.cache_write_tokens;
        } else {
            summary.turns_total += 1;
        }
    }
    summary.prompt_tokens_total =
        summary.input_tokens + summary.cache_read_tokens + summary.cache_write_tokens;
    summary.request_tokens_total = summary.prompt_tokens_total + summary.output_tokens;
    let denom = summary.prompt_tokens_total;
    if denom > 0 {
        let numerator = if include_cache_write_in_hit_rate {
            summary.cache_read_tokens + summary.cache_write_tokens
        } else {
            summary.cache_read_tokens
        };
        summary.cache_hit_rate = (numerator as f64) / (denom as f64);
    }
    summary
}

pub fn load_token_buckets(usage_path: &Path) -> Vec<TokenBucket> {
    let file = load_usage_file(usage_path);
    let mut by_day: BTreeMap<String, TokenBucket> = BTreeMap::new();
    for ev in &file.events {
        if ev.kind != KIND_PROVIDER {
            continue;
        }
        let date = format_day(&ev.at);
        let entry = by_day.entry(date.clone()).or_insert_with(|| TokenBucket {
            date,
            ..Default::default()
        });
        entry.requests += 1;
        entry.input_tokens += ev.input_tokens;
        entry.output_tokens += ev.output_tokens;
        entry.cache_read_tokens += ev.cache_read_tokens;
        entry.cache_write_tokens += ev.cache_write_tokens;
    }
    by_day.into_values().collect()
}

pub fn load_provider_spend_summary(usage_path: &Path) -> Vec<ProviderSpendItem> {
    let file = load_usage_file(usage_path);
    let mut by_key: BTreeMap<(String, String), ProviderSpendItem> = BTreeMap::new();
    for ev in &file.events {
        if ev.kind != KIND_PROVIDER || ev.spend_cleared {
            continue;
        }
        let provider = ev.provider.clone();
        let model = ev.model.clone();
        let entry = by_key
            .entry((provider.clone(), model.clone()))
            .or_insert_with(|| ProviderSpendItem {
                provider,
                model,
                ..Default::default()
            });
        entry.requests += 1;
        entry.input_tokens += ev.input_tokens;
        entry.output_tokens += ev.output_tokens;
        entry.cache_read_tokens += ev.cache_read_tokens;
        entry.cache_write_tokens += ev.cache_write_tokens;
    }
    by_key.into_values().collect()
}

pub fn load_recent_request_metrics(
    usage_path: &Path,
    limit: usize,
    offset: usize,
) -> Vec<RequestMetricRow> {
    let file = load_usage_file(usage_path);
    file.events
        .iter()
        .rev()
        .filter(|e| e.kind == KIND_PROVIDER)
        .skip(offset)
        .take(if limit == 0 { 100 } else { limit })
        .map(event_to_row)
        .collect()
}

pub fn count_recent_request_metrics(usage_path: &Path) -> usize {
    let file = load_usage_file(usage_path);
    file.events
        .iter()
        .filter(|e| e.kind == KIND_PROVIDER)
        .count()
}

pub fn count_abnormal_request_metrics(usage_path: &Path) -> usize {
    let file = load_usage_file(usage_path);
    file.events
        .iter()
        .filter(|e| {
            e.kind == KIND_PROVIDER
                && !e.status.is_empty()
                && !e.status.eq_ignore_ascii_case("completed")
        })
        .count()
}

pub fn count_degraded_request_metrics(usage_path: &Path) -> usize {
    let file = load_usage_file(usage_path);
    file.events
        .iter()
        .filter(|e| e.kind == KIND_PROVIDER && !e.degraded.trim().is_empty())
        .count()
}

pub fn reset_usage_file(usage_path: &Path) -> std::io::Result<()> {
    if usage_path.exists() {
        fs::remove_file(usage_path)?;
    }
    Ok(())
}

fn event_to_row(ev: &UsageEvent) -> RequestMetricRow {
    RequestMetricRow {
        event_id: ev.event_id.clone(),
        timestamp: ev.at.0.to_string(),
        status: ev.status.clone(),
        model: ev.model.clone(),
        provider: ev.provider.clone(),
        input_tokens: ev.input_tokens,
        output_tokens: ev.output_tokens,
        cache_read_tokens: ev.cache_read_tokens,
        cache_write_tokens: ev.cache_write_tokens,
        error_code: ev.error_code.clone(),
        degraded: !ev.degraded.trim().is_empty(),
    }
}

fn format_day(ts: &cursor_backend::history::Timestamp) -> String {
    let date = ts.0.date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        date.month() as u8,
        date.day()
    )
}
