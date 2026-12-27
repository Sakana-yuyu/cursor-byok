//! Request comparison lab (Go `internal/requestlab`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::historymetrics::{RequestMetricRow, load_recent_request_metrics};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestComparison {
    pub left: Option<RequestMetricRow>,
    pub right: Option<RequestMetricRow>,
    pub input_tokens_delta: i64,
    pub output_tokens_delta: i64,
    pub cache_read_delta: i64,
}

pub fn list_sources(usage_path: &Path, limit: usize) -> Vec<RequestMetricRow> {
    load_recent_request_metrics(usage_path, limit, 0)
}

pub fn build_comparison(usage_path: &Path, left_id: &str, right_id: &str) -> RequestComparison {
    let rows = load_recent_request_metrics(usage_path, 500, 0);
    let left = rows.iter().find(|r| r.event_id == left_id).cloned();
    let right = rows.iter().find(|r| r.event_id == right_id).cloned();
    let (in_d, out_d, cr_d) = match (&left, &right) {
        (Some(l), Some(r)) => (
            r.input_tokens - l.input_tokens,
            r.output_tokens - l.output_tokens,
            r.cache_read_tokens - l.cache_read_tokens,
        ),
        _ => (0, 0, 0),
    };
    RequestComparison {
        left,
        right,
        input_tokens_delta: in_d,
        output_tokens_delta: out_d,
        cache_read_delta: cr_d,
    }
}

pub fn export_sanitized_comparison(comp: &RequestComparison) -> Result<String, String> {
    let raw = serde_json::to_string_pretty(comp).map_err(|e| e.to_string())?;
    Ok(cursor_backend::delegation_sanitize::sanitize_text(&raw, ""))
}
