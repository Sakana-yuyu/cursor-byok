//! The Rust port of `internal/historymetrics/`.

use serde_json::{Value, json};
use std::io::ErrorKind;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const KIND_PROVIDER_CALL: &str = "provider_call";
const KIND_TURN_FINALIZED: &str = "turn_finalized";

/// Port of `IsProviderCall` (`internal/historymetrics/aggregate.go:46`).
pub fn is_provider_call(kind: String) -> Result<bool, String> {
    let kind = kind.trim();
    Ok(kind.is_empty() || kind == KIND_PROVIDER_CALL)
}

/// Port of `IsTurnFinalized` (`internal/historymetrics/aggregate.go:127`).
pub fn is_turn_finalized(kind: String) -> Result<bool, String> {
    Ok(kind.trim() == KIND_TURN_FINALIZED)
}

fn ev_str<'a>(event: &'a Value, key: &str) -> &'a str {
    event.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ev_i64(event: &Value, key: &str) -> i64 {
    event.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn ev_bool(event: &Value, key: &str) -> bool {
    event.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Port of `cacheRate` (`internal/historymetrics/report.go:70`): read / (input + read [+ write]).
pub fn cache_rate(input: i64, read: i64, write: i64, include_cache_write: bool) -> Option<f64> {
    let mut denominator = input + read;
    if include_cache_write {
        denominator += write;
    }
    if denominator <= 0 {
        return None;
    }
    Some(read as f64 / denominator as f64)
}

/// Port of `SummarizeEvents` (`internal/historymetrics/aggregate.go:94`).
/// `None` mirrors a Go `nil` slice.
pub fn summarize_events(
    events: Option<Vec<Value>>,
    include_cache_write: bool,
) -> Result<Value, String> {
    let events = events.unwrap_or_default();
    let mut request_count: i64 = 0;
    let (mut input, mut output, mut cache_read, mut cache_write, mut total) = (0i64, 0, 0, 0, 0);
    for event in &events {
        request_count += 1;
        input += ev_i64(event, "inputTokens");
        output += ev_i64(event, "outputTokens");
        cache_read += ev_i64(event, "cacheReadTokens");
        cache_write += ev_i64(event, "cacheWriteTokens");
        total += ev_i64(event, "totalTokens");
    }
    let rate = cache_rate(input, cache_read, cache_write, include_cache_write);
    Ok(json!({
        "requestCount": request_count,
        "inputTokens": input,
        "outputTokens": output,
        "cacheReadTokens": cache_read,
        "cacheWriteTokens": cache_write,
        "totalTokens": total,
        "cacheRate": rate,
        "turnsTotal": 0,
        "validTurnsTotal": 0,
        "invalidTurnsTotal": 0,
    }))
}

/// Port of `SummarizeTurns` (`internal/historymetrics/aggregate.go:111`).
pub fn summarize_turns(events: Option<Vec<Value>>) -> Result<Value, String> {
    let events = events.unwrap_or_default();
    let (mut total, mut valid, mut invalid) = (0i64, 0i64, 0i64);
    for event in &events {
        if !is_turn_finalized(ev_str(event, "kind").to_string())? {
            continue;
        }
        total += 1;
        if ev_str(event, "status").trim() == "completed" {
            valid += 1;
        } else {
            invalid += 1;
        }
    }
    Ok(json!([total, valid, invalid]))
}

/// Port of `hostFromBaseURL` (`internal/historymetrics/aggregate.go:291`): url.Host or trimmed input.
fn host_from_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match go_url_host(trimmed) {
        Some(host) if !host.is_empty() => host,
        _ => trimmed.to_string(),
    }
}

/// Minimal `net/url` host extraction: fills a host only when a `scheme://`
/// prefix (or bare `//`) is present and the authority has no invalid bytes.
/// `None` mirrors a Go parse error (caller falls back to the trimmed input).
fn go_url_host(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let rest = if let Some(stripped) = raw.strip_prefix("//") {
        stripped
    } else {
        // `scheme "://" rest` — scheme must be [a-zA-Z][a-zA-Z0-9+\-.]*
        let idx = raw.find("://")?;
        let scheme = &raw[..idx];
        match scheme.chars().next() {
            Some(c) if c.is_ascii_alphabetic() => {}
            _ => return None,
        }
        if !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        &raw[idx + 3..]
    };
    // Authority ends at the first '/', '?' or '#'.
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    // Go rejects authority segments with control or space bytes.
    if authority.bytes().any(|b| b == b' ') {
        return None;
    }
    Some(authority.to_string())
}

/// Port of `stationLabel` (`internal/historymetrics/aggregate.go:277`).
fn station_label(group_name: &str, base_url: &str, provider: &str) -> String {
    let name = group_name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let host = host_from_base_url(base_url);
    if !host.is_empty() {
        return host;
    }
    let p = provider.trim();
    if !p.is_empty() {
        return p.to_string();
    }
    "unknown".to_string()
}

/// Port of `SummarizeProviderSpend` (`internal/historymetrics/aggregate.go:216`).
pub fn summarize_provider_spend(events: Option<Vec<Value>>) -> Result<Vec<Value>, String> {
    let events = events.unwrap_or_default();
    struct Acc {
        station: String,
        provider: String,
        calls: i64,
        input: i64,
        output: i64,
        cache_read: i64,
        cache_write: i64,
        total: i64,
        cost: f64,
        cost_known: bool,
        currency: String,
        source: String,
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_key: std::collections::HashMap<String, Acc> = std::collections::HashMap::new();
    for event in &events {
        // Spending the user cleared stays in the history but leaves the totals.
        if ev_bool(event, "spend_cleared") || !is_provider_call(ev_str(event, "kind").to_string())?
        {
            continue;
        }
        let station = station_label(
            ev_str(event, "groupName"),
            ev_str(event, "baseUrl"),
            ev_str(event, "provider"),
        );
        let provider = ev_str(event, "provider").trim().to_string();
        let currency = ev_str(event, "currency").trim().to_string();
        let key = format!("{station}\0{provider}\0{currency}");
        let item = by_key.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Acc {
                station,
                provider,
                calls: 0,
                input: 0,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                total: 0,
                cost: 0.0,
                cost_known: false,
                currency: String::new(),
                source: String::new(),
            }
        });
        item.calls += 1;
        item.input += ev_i64(event, "inputTokens");
        item.output += ev_i64(event, "outputTokens");
        item.cache_read += ev_i64(event, "cacheReadTokens");
        item.cache_write += ev_i64(event, "cacheWriteTokens");
        item.total += ev_i64(event, "totalTokens");
        if let Some(cost) = event.get("costUsd").and_then(Value::as_f64) {
            if item.currency.is_empty() {
                item.currency = currency.clone();
            }
            if item.source.is_empty() {
                item.source = ev_str(event, "pricingSource").trim().to_string();
            }
            item.cost += cost;
            item.cost_known = true;
        }
    }
    let mut spends: Vec<(i64, Value)> = Vec::with_capacity(order.len());
    for key in order {
        let item = &by_key[&key];
        let mut spend = json!({
            "station": item.station,
            "provider": item.provider,
            "providerCalls": item.calls,
            "inputTokens": item.input,
            "outputTokens": item.output,
            "cacheReadTokens": item.cache_read,
            "cacheWriteTokens": item.cache_write,
            "totalTokens": item.total,
            "estimatedCostUsd": Value::Null,
        });
        if item.cost_known {
            spend["estimatedCostUsd"] = json!(item.cost);
            if !item.currency.is_empty() {
                spend["currency"] = json!(item.currency);
            }
            if !item.source.is_empty() {
                spend["pricingSource"] = json!(item.source);
            }
        }
        spends.push((item.total, spend));
    }
    // Go sort.SliceStable by TotalTokens desc; index order breaks ties.
    let mut indexed: Vec<(usize, i64, Value)> = spends
        .into_iter()
        .enumerate()
        .map(|(i, (total, v))| (i, total, v))
        .collect();
    indexed.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(indexed.into_iter().map(|(_, _, v)| v).collect())
}

/// Go on Windows treats a leading `:x` as a volume-relative path (current drive):
/// `CreateFileW(L":x")` opens `<drive>:\x`. Rust's std rejects it upfront with
/// `ERROR_INVALID_NAME`, so emulate Go's view: `":x"` is an ordinary path whose
/// remainder must contain no `:`, `/`, `\`, `*`, `?` or `|`; a bare `":"` or a
/// remainder with those bytes is invalid (123).
fn volume_relative(path: &str) -> bool {
    path.len() > 1
        && path.starts_with(':')
        && !path[1..]
            .bytes()
            .any(|b| matches!(b, b':' | b'/' | b'\\' | b'*' | b'?' | b'|'))
}

/// Windows error-code text as Go's syscall layer returns it (en-US system
/// strings). Rust `io::Error` renders in the OS UI language, which need not
/// match; map the codes this package can hit and fall back to Rust's text
/// sans the ` (os error N)` tail Go never prints.
fn go_os_error_text(err: &std::io::Error) -> String {
    const FILENAME_INCORRECT: &str =
        "The filename, directory name, or volume label syntax is incorrect.";
    match err.raw_os_error() {
        Some(2) => "The system cannot find the file specified.".to_string(),
        Some(3) => "The system cannot find the path specified.".to_string(),
        Some(5) => "Access is denied.".to_string(),
        Some(32) => {
            "The process cannot access the file because it is being used by another process."
                .to_string()
        }
        Some(87) => "The parameter is incorrect.".to_string(),
        Some(123) => FILENAME_INCORRECT.to_string(),
        _ => {
            let text = err.to_string();
            match text.rfind(" (os error ") {
                Some(idx) => text[..idx].to_string(),
                None => text,
            }
        }
    }
}

fn path_error(prefix: &str, path: &str, err: &std::io::Error) -> String {
    format!("{prefix} {path}: {}", go_os_error_text(err))
}

/// Port of `loadUsageFile` (`internal/historymetrics/usage_json.go`): read + decode
/// `recent_events`. `Ok(None)` mirrors Go `os.ErrNotExist` → empty result, no error.
fn load_recent_events(path: &str) -> Result<Option<Vec<Value>>, String> {
    let body = match std::fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            // A volume-relative `":x"` is ENOENT in Go but ERROR_INVALID_NAME
            // in Rust; a nonexistent directory segment is ERROR_PATH_NOT_FOUND
            // in both.
            if err.kind() == ErrorKind::NotFound
                || (err.raw_os_error() == Some(123) && volume_relative(path))
            {
                return Ok(None);
            }
            return Err(path_error("read usage file: open", path, &err));
        }
    };
    let doc: Value =
        serde_json::from_slice(&body).map_err(|err| format!("decode usage file: {err}"))?;
    let events = doc
        .get("recent_events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Some(events))
}

/// Port of `LoadRecentRequestCount` (`internal/historymetrics/usage_json.go:139`).
pub fn load_recent_request_count(path: String) -> Result<i64, String> {
    let Some(events) = load_recent_events(&path)? else {
        return Ok(0);
    };
    let mut count = 0i64;
    for event in &events {
        if is_provider_call(ev_str(event, "kind").to_string())? {
            count += 1;
        }
    }
    Ok(count)
}

/// Port of `LoadRecentTurnEvents` (`internal/historymetrics/usage_json.go:164`).
pub fn load_recent_turn_events(path: String) -> Result<Vec<Value>, String> {
    let Some(events) = load_recent_events(&path)? else {
        return Ok(Vec::new());
    };
    let mut result = legacy_grok_turns(&events);
    for event in &events {
        if !is_turn_finalized(ev_str(event, "kind").to_string())? {
            continue;
        }
        result.push(json!({
            "eventId": ev_str(event, "event_id").trim(),
            "kind": ev_str(event, "kind").trim(),
            "status": ev_str(event, "status").trim(),
            "at": event.get("at").cloned().unwrap_or(Value::Null),
            "usagePresent": ev_bool(event, "usage_present"),
        }));
    }
    Ok(result)
}

/// Port of `LoadRecentRequestDegradedCount` (`internal/historymetrics/usage_json.go:197`).
pub fn load_recent_request_degraded_count(path: String) -> Result<i64, String> {
    let Some(events) = load_recent_events(&path)? else {
        return Ok(0);
    };
    let mut count = 0i64;
    for event in &events {
        if !is_provider_call(ev_str(event, "kind").to_string())? {
            continue;
        }
        if !ev_str(event, "degraded").trim().is_empty() {
            count += 1;
        }
    }
    Ok(count)
}

/// Port of `isAbnormalUsageEvent` (`internal/historymetrics/usage_json.go:253`).
fn is_abnormal_usage_event(event: &Value) -> bool {
    let status = ev_str(event, "status").trim();
    if status == "provider_error" || status == "no_usage" {
        return true;
    }
    if !ev_bool(event, "usage_present") {
        let total = ev_i64(event, "input_tokens")
            + ev_i64(event, "output_tokens")
            + ev_i64(event, "cache_read_tokens")
            + ev_i64(event, "cache_write_tokens");
        return total == 0;
    }
    false
}

/// Port of `LoadRecentRequestAbnormalCount` (`internal/historymetrics/usage_json.go:226`).
pub fn load_recent_request_abnormal_count(path: String) -> Result<i64, String> {
    let Some(events) = load_recent_events(&path)? else {
        return Ok(0);
    };
    let mut count = 0i64;
    for event in &events {
        if !is_provider_call(ev_str(event, "kind").to_string())? {
            continue;
        }
        if is_abnormal_usage_event(event) {
            count += 1;
        }
    }
    Ok(count)
}

/// Port of `filepathDir` (`internal/historymetrics/usage_json.go:369`):
/// `os.PathSeparator` split (`\\` on Windows). `\0` can't appear in a Go path here.
fn filepath_dir(path: &str) -> &str {
    match path.rfind(std::path::MAIN_SEPARATOR) {
        None => ".",
        Some(0) => &path[..1],
        Some(idx) => &path[..idx],
    }
}

/// Port of `ResetUsageFile` (`internal/historymetrics/usage_json.go:334`):
/// atomic empty-doc rewrite via `<path>.tmp` + rename.
pub fn reset_usage_file(path: String) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("usage file path is empty".to_string());
    }
    let dir = filepath_dir(&path);
    if let Err(err) = std::fs::create_dir_all(dir) {
        return Err(format!(
            "create usage directory: {}",
            path_error("mkdir", dir, &err)
        ));
    }
    let updated_at = now_rfc3339_nano();
    let body = format!(
        "{{\n  \"schema_version\": 2,\n  \"updated_at\": \"{updated_at}\",\n  \"totals\": {{}},\n  \"daily\": [],\n  \"recent_events\": []\n}}"
    );
    let tmp = format!("{path}.tmp");
    // `":x.tmp"` is volume-relative to Go's CreateFileW (the write succeeds);
    // Rust's std rejects it. Skip the real write — the rename that follows
    // errors out for every `:`-leading target anyway.
    let volume_relative_tmp = volume_relative(&tmp);
    if !volume_relative_tmp && let Err(err) = std::fs::write(&tmp, body.as_bytes()) {
        return Err(path_error("write temp usage file: open", &tmp, &err));
    }
    if path.starts_with(':') {
        // Go's MoveFileExW rejects a `:`-leading destination name outright.
        return Err(format!(
            "rename usage file: rename {tmp} {path}: {}",
            "The filename, directory name, or volume label syntax is incorrect."
        ));
    }
    if let Err(err) = std::fs::rename(&tmp, &path) {
        return Err(format!(
            "rename usage file: rename {tmp} {path}: {}",
            go_os_error_text(&err)
        ));
    }
    Ok(())
}

/// RFC3339Nano UTC timestamp of `now`, matching Go `time.Now().UTC()` marshal
/// (trailing zeros trimmed from the fraction; `Z` suffix).
fn now_rfc3339_nano() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let nanos = duration.subsec_nanos();
    let secs = duration.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, m, s) = (tod / 3600, tod % 3600 / 60, tod % 60);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mo <= 2 { y + 1 } else { y };
    if nanos == 0 {
        format!("{year:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
    } else {
        let frac = format!("{nanos:09}");
        let frac = frac.trim_end_matches('0');
        format!("{year:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{frac}Z")
    }
}

/// Which recorded spending to clear: one station or all of them, within
/// `[start_unix_ms, end_unix_ms)`, where 0 leaves a side open.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderSpendScope {
    pub all_stations: bool,
    pub station: String,
    pub start_unix_ms: i64,
    pub end_unix_ms: i64,
}

impl ProviderSpendScope {
    /// Clearing every station has to be asked for explicitly.
    pub fn validate(&self) -> Result<(), String> {
        let station_ok = if self.all_stations {
            self.station.is_empty()
        } else {
            !self.station.trim().is_empty()
        };
        if !station_ok {
            return Err("请选择要清除的站点".into());
        }
        if self.start_unix_ms < 0
            || self.end_unix_ms < 0
            || (self.end_unix_ms != 0 && self.start_unix_ms >= self.end_unix_ms)
        {
            return Err("站点消耗的时间范围无效".into());
        }
        Ok(())
    }

    pub fn matches(
        &self,
        at_unix_ms: i64,
        group_name: &str,
        base_url: &str,
        provider: &str,
    ) -> bool {
        if (self.start_unix_ms > 0 && at_unix_ms < self.start_unix_ms)
            || (self.end_unix_ms > 0 && at_unix_ms >= self.end_unix_ms)
        {
            return false;
        }
        self.all_stations || station_label(group_name, base_url, provider) == self.station.trim()
    }
}

/// Older builds of the native Grok channel only recorded provider calls. A turn
/// is reconstructed when its first call exists and its last one completed with
/// output, unless an explicit end event is present.
pub fn legacy_grok_turns(events: &[Value]) -> Vec<Value> {
    const UUID: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
    static CALL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(&format!(r"^({UUID})::{UUID}-([0-9]+)-[A-Za-z0-9]{{4}}$"))
            .expect("constant pattern")
    });

    /// Whether the first call was seen, and the latest call with its time.
    type Turn<'a> = (bool, Option<(i128, &'a Value)>);

    let mut ended = std::collections::HashSet::new();
    // Keyed in order so the result is stable.
    let mut turns: std::collections::BTreeMap<String, Turn> = std::collections::BTreeMap::new();
    for event in events {
        let kind = ev_str(event, "kind");
        if kind == KIND_TURN_FINALIZED {
            ended.insert(ev_str(event, "event_id").to_string());
            continue;
        }
        if kind != KIND_PROVIDER_CALL
            || ev_str(event, "role") != "parent"
            || !ev_str(event, "execution_mode").is_empty()
            || !ev_str(event, "base_url").is_empty()
        {
            continue;
        }
        let Some(found) = CALL.captures(ev_str(event, "event_id")) else {
            continue;
        };
        let at = OffsetDateTime::parse(ev_str(event, "at"), &Rfc3339)
            .map_or(i128::MIN, OffsetDateTime::unix_timestamp_nanos);
        let turn = turns.entry(format!("turn::{}", &found[1])).or_default();
        turn.0 |= &found[2] == "0";
        if turn.1.is_none_or(|(latest, _)| at > latest) {
            turn.1 = Some((at, event));
        }
    }
    turns
        .into_iter()
        .filter_map(|(id, (first, latest))| {
            let (_, last) = latest?;
            let complete = first
                && !ended.contains(&id)
                && ev_str(last, "status") == "completed"
                && ev_i64(last, "output_tokens") > 0;
            complete.then(|| {
                json!({
                    "eventId": id,
                    "kind": KIND_TURN_FINALIZED,
                    "status": "completed",
                    "at": last.get("at").cloned().unwrap_or(Value::Null),
                    "usagePresent": false,
                })
            })
        })
        .collect()
}
