//! The file that counts provider calls and turns: totals, per-day figures and
//! the latest events (Go `usage_store.go`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use cursor_core::historymetrics::{ProviderSpendScope, is_provider_call};
use serde::{Deserialize, Serialize};

use crate::history::Timestamp;
use crate::history::store::{lock_file, write_atomic};
use crate::history::wire::indent;

pub const FILE_NAME: &str = "usage.json";
pub const SCHEMA_VERSION: i64 = 2;
/// How many of the latest events are kept.
pub const RECENT_EVENT_LIMIT: usize = 10_000;
pub const KIND_PROVIDER: &str = "provider_call";
pub const KIND_TURN: &str = "turn_finalized";
pub const TURN_STATUS_DONE: &str = "completed";
/// Events written to disk together at the latest; the caller also flushes a
/// short while after the first one waits (Go: two seconds).
pub const WRITE_MAX_BATCH: usize = 50;
/// How many events may wait when the disk keeps failing; past it the oldest
/// half is dropped.
pub const PENDING_HARD_LIMIT: usize = 10_000;

fn is_false(value: &bool) -> bool {
    !*value
}
fn is_zero(value: &i64) -> bool {
    *value == 0
}
fn is_empty(value: &str) -> bool {
    value.is_empty()
}

/// One provider call or finished turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    #[serde(skip_serializing_if = "is_false")]
    pub spend_cleared: bool,
    pub event_id: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub status: String,
    pub at: Timestamp,
    #[serde(skip_serializing_if = "is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub role: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub parent_model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub logical_model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub provider_model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub model_group_id: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub task_id: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub execution_mode: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub supervisor_model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub reviewer_model: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub base_url: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub group_name: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub error_code: String,
    #[serde(skip_serializing_if = "is_empty")]
    pub degraded: String,
    #[serde(rename = "ttft_ms", skip_serializing_if = "is_zero")]
    pub ttft_ms: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub duration_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
    pub usage_present: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub provider_calls: i64,
    pub turns_total: i64,
    pub valid_turns_total: i64,
    pub invalid_turns_total: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Daily {
    pub date: String,
    pub provider_calls: i64,
    pub turns_total: i64,
    pub valid_turns_total: i64,
    pub invalid_turns_total: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Document {
    pub schema_version: i64,
    pub updated_at: Timestamp,
    pub totals: Totals,
    pub daily: Option<Vec<Daily>>,
    #[serde(alias = "events")]
    pub recent_events: Option<Vec<Event>>,
}

/// What one event adds to the figures.
#[derive(Clone, Copy, Debug, Default)]
struct Delta {
    provider_calls: i64,
    turns_total: i64,
    valid_turns_total: i64,
    invalid_turns_total: i64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    total_tokens: i64,
}

impl Delta {
    fn negated(self) -> Delta {
        Delta {
            provider_calls: -self.provider_calls,
            turns_total: -self.turns_total,
            valid_turns_total: -self.valid_turns_total,
            invalid_turns_total: -self.invalid_turns_total,
            input_tokens: -self.input_tokens,
            output_tokens: -self.output_tokens,
            cache_read_tokens: -self.cache_read_tokens,
            cache_write_tokens: -self.cache_write_tokens,
            total_tokens: -self.total_tokens,
        }
    }
}

fn non_negative(value: i64) -> i64 {
    value.max(0)
}

/// Anything but a finished turn counts as a provider call.
pub fn normalize_kind(kind: &str) -> &'static str {
    if kind.trim() == KIND_TURN {
        KIND_TURN
    } else {
        KIND_PROVIDER
    }
}

fn event_delta(event: &Event) -> Delta {
    if normalize_kind(&event.kind) == KIND_TURN {
        let done = event.status.trim() == TURN_STATUS_DONE;
        return Delta {
            turns_total: 1,
            valid_turns_total: i64::from(done),
            invalid_turns_total: i64::from(!done),
            ..Delta::default()
        };
    }
    Delta {
        provider_calls: 1,
        input_tokens: non_negative(event.input_tokens),
        output_tokens: non_negative(event.output_tokens),
        cache_read_tokens: non_negative(event.cache_read_tokens),
        cache_write_tokens: non_negative(event.cache_write_tokens),
        total_tokens: non_negative(event.total_tokens),
        ..Delta::default()
    }
}

macro_rules! add_delta {
    ($target:expr, $delta:expr) => {{
        $target.provider_calls = non_negative($target.provider_calls + $delta.provider_calls);
        $target.turns_total = non_negative($target.turns_total + $delta.turns_total);
        $target.valid_turns_total =
            non_negative($target.valid_turns_total + $delta.valid_turns_total);
        $target.invalid_turns_total =
            non_negative($target.invalid_turns_total + $delta.invalid_turns_total);
        $target.input_tokens = non_negative($target.input_tokens + $delta.input_tokens);
        $target.output_tokens = non_negative($target.output_tokens + $delta.output_tokens);
        $target.cache_read_tokens =
            non_negative($target.cache_read_tokens + $delta.cache_read_tokens);
        $target.cache_write_tokens =
            non_negative($target.cache_write_tokens + $delta.cache_write_tokens);
        $target.total_tokens = non_negative($target.total_tokens + $delta.total_tokens);
    }};
}

/// The calendar day of a moment, in UTC.
fn day(at: Timestamp) -> String {
    let date = at.0.to_offset(time::UtcOffset::UTC).date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

impl Document {
    fn empty() -> Document {
        Document {
            schema_version: SCHEMA_VERSION,
            daily: Some(Vec::new()),
            recent_events: Some(Vec::new()),
            ..Document::default()
        }
    }

    fn apply(&mut self, at: Timestamp, delta: Delta) {
        add_delta!(self.totals, delta);
        let date = day(at);
        let daily = self.daily.get_or_insert_with(Vec::new);
        if let Some(item) = daily.iter_mut().find(|item| item.date == date) {
            add_delta!(item, delta);
            return;
        }
        let mut item = Daily {
            date,
            ..Daily::default()
        };
        add_delta!(item, delta);
        daily.push(item);
    }

    /// The events newest first, with the events' index by id.
    pub fn events(&self) -> &[Event] {
        self.recent_events.as_deref().unwrap_or_default()
    }

    /// Records events: a repeated id replaces the earlier one in the figures
    /// and moves to the front.
    fn record(&mut self, events: Vec<Event>) {
        let mut index: HashMap<String, Event> = HashMap::new();
        for event in self.events() {
            let id = event.event_id.trim().to_owned();
            if id.is_empty() {
                continue;
            }
            let mut event = event.clone();
            event.kind = normalize_kind(&event.kind).into();
            index.insert(id, event);
        }
        for mut event in events {
            if let Some(old) = index.get(&event.event_id) {
                // A settled call may add tokens; the clearing stays.
                event.spend_cleared = old.spend_cleared;
                self.apply(old.at, event_delta(old).negated());
            }
            self.apply(event.at, event_delta(&event));
            let recent = self.recent_events.get_or_insert_with(Vec::new);
            recent.retain(|item| item.event_id.trim() != event.event_id);
            recent.insert(0, event.clone());
            if recent.len() > RECENT_EVENT_LIMIT {
                for dropped in recent.split_off(RECENT_EVENT_LIMIT) {
                    index.remove(dropped.event_id.trim());
                }
            }
            index.insert(event.event_id.clone(), event);
        }
    }
}

pub fn read_document(path: &Path) -> Result<Document, String> {
    let body = match std::fs::read(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Document::empty());
        }
        Err(error) => return Err(format!("read usage file: {error}")),
    };
    let mut doc: Document =
        serde_json::from_slice(&body).map_err(|error| format!("decode usage file: {error}"))?;
    if doc.schema_version == 0 {
        doc.schema_version = 1;
    }
    if let Some(events) = doc.recent_events.as_mut() {
        events.truncate(RECENT_EVENT_LIMIT);
    }
    Ok(doc)
}

fn write_document(path: &Path, doc: &Document) -> Result<(), String> {
    let mut body = indent(&serde_json::to_string(doc).map_err(|e| format!("marshal json: {e}"))?);
    body.push('\n');
    write_atomic(path, body.as_bytes()).map_err(|e| e.to_string())
}

/// What an upserted event asks of the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queued {
    /// Nothing to do: the event was ignored or already written.
    Nothing,
    /// Written to disk now, because enough events had piled up.
    Flushed,
    /// Waiting; the caller flushes after the debounce time, restarting it for
    /// each new event.
    Waiting,
}

/// The usage file of a history folder, written in batches.
pub struct UsageStore {
    path: PathBuf,
    pending: Mutex<Vec<Event>>,
}

impl UsageStore {
    pub fn new(history_root: &str) -> Self {
        UsageStore {
            path: Path::new(history_root.trim()).join(FILE_NAME),
            pending: Mutex::new(Vec::new()),
        }
    }

    fn pending(&self) -> MutexGuard<'_, Vec<Event>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn pending_len(&self) -> usize {
        self.pending().len()
    }

    /// 使用与落盘相同的去重逻辑，刷新时立即看到尚在批次中的请求。
    pub fn snapshot(&self) -> Result<Document, String> {
        let pending = self.pending();
        let mut doc = read_document(&self.path)?;
        if !pending.is_empty() {
            doc.record(pending.clone());
        }
        Ok(doc)
    }

    /// Queues an event; the last write of an id wins.
    pub fn upsert_event(&self, mut event: Event) -> Result<Queued, String> {
        event.event_id = event.event_id.trim().into();
        if event.event_id.is_empty() {
            return Ok(Queued::Nothing);
        }
        event.kind = normalize_kind(&event.kind).into();
        event.status = event.status.trim().into();
        if event.at.is_zero() {
            event.at = Timestamp::now();
        }
        event.at = Timestamp(event.at.0.to_offset(time::UtcOffset::UTC));
        event.input_tokens = non_negative(event.input_tokens);
        event.output_tokens = non_negative(event.output_tokens);
        event.cache_read_tokens = non_negative(event.cache_read_tokens);
        event.cache_write_tokens = non_negative(event.cache_write_tokens);
        event.total_tokens = event.input_tokens
            + event.output_tokens
            + event.cache_read_tokens
            + event.cache_write_tokens;
        let mut pending = self.pending();
        if let Some(index) = pending.iter().position(|e| e.event_id == event.event_id) {
            pending.remove(index);
        }
        pending.push(event);
        if pending.len() >= PENDING_HARD_LIMIT {
            let dropped = pending.len() - PENDING_HARD_LIMIT / 2;
            pending.drain(..dropped);
        }
        if pending.len() >= WRITE_MAX_BATCH {
            self.save(&mut pending, None)?;
            return Ok(Queued::Flushed);
        }
        Ok(Queued::Waiting)
    }

    /// Writes what is waiting.
    pub fn flush(&self) -> Result<(), String> {
        let mut pending = self.pending();
        self.save(&mut pending, None)
    }

    /// Writes what is waiting and marks the provider calls of a station as
    /// no longer counting toward its spend.
    pub fn clear_provider_spend(&self, scope: &ProviderSpendScope) -> Result<(), String> {
        scope.validate()?;
        let mut pending = self.pending();
        self.save(&mut pending, Some(scope))
    }

    fn save(
        &self,
        pending: &mut Vec<Event>,
        clear: Option<&ProviderSpendScope>,
    ) -> Result<(), String> {
        if pending.is_empty() && clear.is_none() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create usage directory: {e}"))?;
        }
        let mut lock_path = self.path.clone().into_os_string();
        lock_path.push(".lock");
        let _lock = lock_file(Path::new(&lock_path)).map_err(|e| e.to_string())?;
        let mut doc = read_document(&self.path)?;
        let events = pending.clone();
        let had_events = !events.is_empty();
        doc.record(events);
        if let Some(scope) = clear {
            let mut changed = false;
            if let Some(recent) = doc.recent_events.as_mut() {
                for event in recent.iter_mut() {
                    let at_ms = (event.at.0.unix_timestamp_nanos() / 1_000_000) as i64;
                    if !event.spend_cleared
                        && is_provider_call(event.kind.clone())?
                        && scope.matches(at_ms, &event.group_name, &event.base_url, &event.provider)
                    {
                        event.spend_cleared = true;
                        changed = true;
                    }
                }
            }
            if !changed && !had_events {
                return Ok(());
            }
        }
        doc.updated_at = Timestamp::now();
        write_document(&self.path, &doc)?;
        pending.clear();
        Ok(())
    }

    /// Empties all figures and drops what was waiting.
    pub fn reset(&self) -> Result<(), String> {
        let mut pending = self.pending();
        pending.clear();
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create usage directory: {e}"))?;
        }
        let mut lock_path = self.path.clone().into_os_string();
        lock_path.push(".lock");
        let _lock = lock_file(Path::new(&lock_path)).map_err(|e| e.to_string())?;
        let mut doc = Document::empty();
        doc.updated_at = Timestamp::now();
        write_document(&self.path, &doc)
    }

    /// The summed event for an id or for all `id::...` events under it.
    pub fn lookup_event(&self, needle: &str) -> Result<Option<Event>, String> {
        let needle = needle.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let pending = self.pending();
        let doc = read_document(&self.path)?;
        let mut events: HashMap<String, Event> = HashMap::new();
        for event in doc.events() {
            let id = event.event_id.trim().to_owned();
            if !id.is_empty() {
                events.insert(id, event.clone());
            }
        }
        for event in pending.iter() {
            events.insert(event.event_id.clone(), event.clone());
        }
        let mut aggregate: Option<Event> = None;
        for event in events.values() {
            let id = event.event_id.trim();
            if id != needle && !id.starts_with(&format!("{needle}::")) {
                continue;
            }
            let total = aggregate.get_or_insert_with(|| Event {
                event_id: needle.into(),
                at: event.at,
                ..Event::default()
            });
            if event.at > total.at {
                total.at = event.at;
            }
            total.input_tokens += non_negative(event.input_tokens);
            total.output_tokens += non_negative(event.output_tokens);
            total.cache_read_tokens += non_negative(event.cache_read_tokens);
            total.cache_write_tokens += non_negative(event.cache_write_tokens);
            total.total_tokens += non_negative(event.total_tokens);
            total.usage_present = total.usage_present || event.usage_present;
        }
        Ok(aggregate)
    }
}
