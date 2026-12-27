//! 从后端使用的同一份统计文档读取首页、时间范围、图表和请求记录。

use std::path::Path;

use cursor_backend::{
    history::Timestamp,
    usage_store::{
        Document, Event as UsageEvent, KIND_PROVIDER, KIND_TURN, TURN_STATUS_DONE, read_document,
    },
};
use cursor_core::historymetrics::{cache_rate, summarize_provider_spend};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeMetricsSummary {
    pub provider_calls_total: i64,
    pub turns_total: i64,
    pub valid_turns_total: i64,
    pub invalid_turns_total: i64,
    pub request_tokens_total: i64,
    pub prompt_tokens_total: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_hit_rate: Option<f64>,
    pub include_cache_write_in_hit_rate: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
    pub cache_rate: Option<f64>,
}

impl Tokens {
    fn add(&mut self, event: &UsageEvent, include_write: bool) {
        self.request_count += 1;
        self.input_tokens += event.input_tokens;
        self.output_tokens += event.output_tokens;
        self.cache_read_tokens += event.cache_read_tokens;
        self.cache_write_tokens += event.cache_write_tokens;
        self.total_tokens += event.total_tokens;
        self.cache_rate = cache_rate(
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
            include_write,
        );
    }
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeSummary {
    #[serde(flatten)]
    pub tokens: Tokens,
    pub turns_total: i64,
    pub valid_turns_total: i64,
    pub invalid_turns_total: i64,
}

#[derive(Debug, Serialize)]
pub struct TokenBucket {
    pub at: Timestamp,
    #[serde(flatten)]
    pub tokens: Tokens,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RequestMetricRow {
    pub event_id: String,
    pub kind: String,
    pub at: Timestamp,
    pub status: String,
    pub model: String,
    pub role: String,
    pub parent_model: String,
    pub logical_model: String,
    pub provider_model: String,
    pub model_group_id: String,
    pub task_id: String,
    pub execution_mode: String,
    pub supervisor_model: String,
    pub reviewer_model: String,
    pub provider: String,
    pub base_url: String,
    pub group_name: String,
    pub error_code: String,
    pub degraded: String,
    pub ttft_ms: i64,
    pub duration_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
    pub usage_present: bool,
    pub cache_rate: Option<f64>,
}

#[derive(Default)]
pub struct Filter {
    pub start_ms: i64,
    pub end_ms: i64,
    pub model: String,
}

impl Filter {
    fn includes_time(&self, at: Timestamp) -> bool {
        let ms = at.0.unix_timestamp_nanos().div_euclid(1_000_000);
        (self.start_ms <= 0 || ms >= i128::from(self.start_ms))
            && (self.end_ms <= 0 || ms < i128::from(self.end_ms))
    }

    fn includes_model(&self, event: &UsageEvent) -> bool {
        self.model.trim().is_empty() || event.model.trim() == self.model.trim()
    }
}

pub struct Metrics {
    doc: Document,
    include_write: bool,
}

fn provider(event: &UsageEvent) -> bool {
    matches!(event.kind.trim(), "" | KIND_PROVIDER)
}

impl Metrics {
    pub fn new(doc: Document, include_write: bool) -> Self {
        Self { doc, include_write }
    }

    /// 最近明细会按容量截断，全量摘要以累计值为准。
    pub fn home(&self) -> HomeMetricsSummary {
        let totals = &self.doc.totals;
        let mut summary = HomeMetricsSummary {
            provider_calls_total: totals.provider_calls,
            turns_total: totals.turns_total,
            valid_turns_total: totals.valid_turns_total,
            invalid_turns_total: totals.invalid_turns_total,
            request_tokens_total: totals.total_tokens,
            prompt_tokens_total: totals.input_tokens
                + totals.cache_read_tokens
                + totals.cache_write_tokens,
            input_tokens: totals.input_tokens,
            output_tokens: totals.output_tokens,
            cache_read_tokens: totals.cache_read_tokens,
            cache_write_tokens: totals.cache_write_tokens,
            cache_hit_rate: cache_rate(
                totals.input_tokens,
                totals.cache_read_tokens,
                totals.cache_write_tokens,
                self.include_write,
            ),
            include_cache_write_in_hit_rate: self.include_write,
        };
        if !self.doc.events().is_empty() && (totals.turns_total == 0 || totals.provider_calls == 0)
        {
            let recent = self.range(&Filter::default());
            if totals.turns_total == 0 {
                summary.turns_total = recent.turns_total;
                summary.valid_turns_total = recent.valid_turns_total;
                summary.invalid_turns_total = recent.invalid_turns_total;
            }
            if totals.provider_calls == 0 {
                summary.provider_calls_total = recent.tokens.request_count;
                if totals.total_tokens == 0 {
                    let t = recent.tokens;
                    summary.input_tokens = t.input_tokens;
                    summary.output_tokens = t.output_tokens;
                    summary.cache_read_tokens = t.cache_read_tokens;
                    summary.cache_write_tokens = t.cache_write_tokens;
                    summary.cache_hit_rate = t.cache_rate;
                    summary.request_tokens_total = t.total_tokens;
                    summary.prompt_tokens_total =
                        t.input_tokens + t.cache_read_tokens + t.cache_write_tokens;
                }
            }
        }
        summary
    }

    /// 轮数来自整轮结束事件。模型筛选只作用于渠道请求，避免把同一轮的多次调用重复计数。
    pub fn range(&self, filter: &Filter) -> RangeSummary {
        let mut summary = RangeSummary::default();
        for event in self
            .doc
            .events()
            .iter()
            .filter(|e| filter.includes_time(e.at))
        {
            if event.kind.trim() == KIND_TURN {
                summary.turns_total += 1;
                if event.status.trim() == TURN_STATUS_DONE {
                    summary.valid_turns_total += 1;
                } else {
                    summary.invalid_turns_total += 1;
                }
            } else if provider(event) && filter.includes_model(event) {
                summary.tokens.add(event, self.include_write);
            }
        }
        if filter.start_ms <= 0 && filter.end_ms <= 0 && self.doc.totals.turns_total > 0 {
            summary.turns_total = self.doc.totals.turns_total;
            summary.valid_turns_total = self.doc.totals.valid_turns_total;
            summary.invalid_turns_total = self.doc.totals.invalid_turns_total;
        }
        summary
    }

    fn providers<'a>(&'a self, filter: &'a Filter) -> impl Iterator<Item = &'a UsageEvent> + 'a {
        self.doc.events().iter().filter(move |event| {
            provider(event) && filter.includes_time(event.at) && filter.includes_model(event)
        })
    }

    pub fn events(&self, filter: &Filter, limit: usize, offset: usize) -> Vec<RequestMetricRow> {
        self.providers(filter)
            .skip(offset)
            .take(if limit == 0 { usize::MAX } else { limit })
            .map(|event| event_to_row(event, self.include_write))
            .collect()
    }

    pub fn count(&self) -> usize {
        self.providers(&Filter::default()).count()
    }

    pub fn abnormal_count(&self) -> usize {
        self.providers(&Filter::default())
            .filter(|event| {
                matches!(event.status.trim(), "provider_error" | "no_usage")
                    || (!event.usage_present
                        && event.input_tokens
                            + event.output_tokens
                            + event.cache_read_tokens
                            + event.cache_write_tokens
                            == 0)
            })
            .count()
    }

    pub fn degraded_count(&self) -> usize {
        self.providers(&Filter::default())
            .filter(|e| !e.degraded.trim().is_empty())
            .count()
    }

    pub fn stations(&self, filter: &Filter) -> Result<Vec<Value>, String> {
        let rows = self
            .providers(filter)
            .filter(|event| !event.spend_cleared)
            .map(|event| serde_json::to_value(event_to_row(event, self.include_write)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        summarize_provider_spend(Some(rows))
    }

    /// 与桌面图表约定一致，按 UTC 对齐起点，保留没有请求的时间段。
    pub fn buckets(&self, filter: &Filter, hours: i64) -> Result<Vec<TokenBucket>, String> {
        let start = filter.start_ms;
        let end = if filter.end_ms > 0 {
            filter.end_ms
        } else {
            OffsetDateTime::now_utc().unix_timestamp() * 1000 + 1000
        };
        if start <= 0 || start >= end {
            return Ok(Vec::new());
        }
        let step = hours.max(1).checked_mul(3_600_000).ok_or("分桶时间无效")?;
        let base = start / step * step;
        let count = 1 + (end - base - 1) / step;
        if count > 100_000 {
            return Err("时间范围过大，请调整分桶间隔".into());
        }
        let mut buckets = Vec::with_capacity(count as usize);
        for i in 0..count {
            let at = OffsetDateTime::from_unix_timestamp((base + step * i) / 1000)
                .map_err(|_| "统计时间超出范围")?;
            buckets.push(TokenBucket {
                at: Timestamp(at),
                tokens: Tokens::default(),
            });
        }
        for event in self.providers(filter) {
            let ms = event.at.0.unix_timestamp_nanos().div_euclid(1_000_000);
            let index = (ms - i128::from(base)) / i128::from(step);
            if let Some(bucket) = buckets.get_mut(index as usize) {
                bucket.tokens.add(event, self.include_write);
            }
        }
        Ok(buckets)
    }
}

pub fn load_home_metrics_summary(path: &Path, include_write: bool) -> HomeMetricsSummary {
    Metrics::new(read_document(path).unwrap_or_default(), include_write).home()
}

pub fn load_recent_request_metrics(
    path: &Path,
    limit: usize,
    offset: usize,
) -> Vec<RequestMetricRow> {
    Metrics::new(read_document(path).unwrap_or_default(), false).events(
        &Filter::default(),
        limit,
        offset,
    )
}

fn event_to_row(ev: &UsageEvent, include_write: bool) -> RequestMetricRow {
    RequestMetricRow {
        event_id: ev.event_id.clone(),
        kind: ev.kind.clone(),
        at: ev.at,
        status: ev.status.clone(),
        model: ev.model.clone(),
        role: ev.role.clone(),
        parent_model: ev.parent_model.clone(),
        logical_model: ev.logical_model.clone(),
        provider_model: ev.provider_model.clone(),
        model_group_id: ev.model_group_id.clone(),
        task_id: ev.task_id.clone(),
        execution_mode: ev.execution_mode.clone(),
        supervisor_model: ev.supervisor_model.clone(),
        reviewer_model: ev.reviewer_model.clone(),
        provider: ev.provider.clone(),
        base_url: ev.base_url.clone(),
        group_name: ev.group_name.clone(),
        error_code: ev.error_code.clone(),
        degraded: ev.degraded.clone(),
        ttft_ms: ev.ttft_ms,
        duration_ms: ev.duration_ms,
        input_tokens: ev.input_tokens,
        output_tokens: ev.output_tokens,
        cache_read_tokens: ev.cache_read_tokens,
        cache_write_tokens: ev.cache_write_tokens,
        total_tokens: ev.total_tokens,
        usage_present: ev.usage_present,
        cache_rate: cache_rate(
            ev.input_tokens,
            ev.cache_read_tokens,
            ev.cache_write_tokens,
            include_write,
        ),
    }
}
