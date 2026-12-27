//! The local response cache for provider calls: exact-match keys, a store with
//! a time limit and least-recently-used eviction, and the rules for which
//! streams may be kept. The cache is off unless settings turn it on.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::history::Timestamp;
use crate::history::store::write_atomic;
use crate::model::go_json;
use crate::model::types::{ContentPart, Message};

/// The disk file format; older or newer files are ignored.
pub const DISK_FILE_VERSION: i64 = 1;
/// How long writes are gathered before the caller flushes them.
pub const SAVE_DEBOUNCE: Duration = Duration::from_secs(2);

/// Finish reasons that mean the answer was cut short, so replaying it would
/// only repeat the cut.
pub fn is_truncation_finish_reason(reason: &str) -> bool {
    matches!(
        reason.trim(),
        "max_output_tokens" | "length" | "content_filter" | "refusal"
    )
}

/// The provider's content policy refused the turn.
pub fn is_policy_blocked_finish_reason(reason: &str) -> bool {
    matches!(
        crate::skill_store::go_lower(reason.trim()).as_str(),
        "content_filter" | "refusal"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    TurnFinished,
    ProviderError,
    TextDelta,
    /// A tool call began, grew or completed.
    ToolActivity,
    Other,
}

/// What the recorder needs to know about one event.
#[derive(Debug, Clone)]
pub struct EventFacts {
    pub kind: EventKind,
    pub finish_reason: String,
    pub has_tool_invocation: bool,
    pub has_error: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

/// Records one stream and decides whether it may be cached.
#[derive(Debug, Clone)]
pub struct StreamRecorder<E> {
    pub events: Vec<E>,
    has_turn_finished: bool,
    has_provider_error: bool,
    finish_reason: String,
    had_assistant_output: bool,
    had_tool_call: bool,
    pub max_input_tokens: i64,
    pub max_output_tokens: i64,
}

impl<E> Default for StreamRecorder<E> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            has_turn_finished: false,
            has_provider_error: false,
            finish_reason: String::new(),
            had_assistant_output: false,
            had_tool_call: false,
            max_input_tokens: 0,
            max_output_tokens: 0,
        }
    }
}

impl<E> StreamRecorder<E> {
    pub fn record(&mut self, event: E, facts: &EventFacts) {
        self.events.push(event);
        match facts.kind {
            EventKind::TurnFinished => {
                self.has_turn_finished = true;
                self.finish_reason = facts.finish_reason.trim().to_string();
            }
            EventKind::ProviderError => self.has_provider_error = true,
            EventKind::TextDelta => self.had_assistant_output = true,
            // A turn with a tool call is never cached: a replay would run the
            // same tool again.
            EventKind::ToolActivity => {
                self.had_assistant_output = true;
                self.had_tool_call = true;
            }
            EventKind::Other => {}
        }
        if facts.has_tool_invocation {
            self.had_assistant_output = true;
        }
        if facts.has_error {
            self.has_provider_error = true;
        }
        self.max_input_tokens = self.max_input_tokens.max(facts.input_tokens);
        self.max_output_tokens = self.max_output_tokens.max(facts.output_tokens);
    }

    /// The stream finished with no error, was not cut short, had some output
    /// and made no tool calls.
    pub fn completed_cleanly(&self) -> bool {
        self.has_turn_finished
            && !self.has_provider_error
            && !self.had_tool_call
            && !is_truncation_finish_reason(&self.finish_reason)
            && self.had_assistant_output
    }
}

/// The parts of a request that decide the answer.
#[derive(Debug, Clone, Default)]
pub struct CacheKeyRequest {
    pub conversation_id: String,
    pub model_id: String,
    pub model_source: String,
    pub mode: i32,
    pub thinking_effort: String,
    pub stable_message_count: i64,
    pub max_tokens: i64,
    pub requested_context_window_tokens: i64,
    pub context_window_tokens: i64,
    pub messages: Vec<Message>,
    /// Tool descriptors as raw JSON.
    pub tools: Vec<String>,
    /// Extra body fields; an empty object counts as none.
    pub request_body_override: serde_json::Map<String, serde_json::Value>,
}

/// Output limits are rounded up to 1024 so small changes do not make a new key.
pub fn normalize_max_tokens(value: i64) -> i64 {
    if value <= 0 {
        return 0;
    }
    (value + 1023) / 1024 * 1024
}

fn quote(text: &str) -> String {
    go_json::quote(text, true)
}

fn content_part_json(part: &ContentPart) -> String {
    let mut out = format!("{{\"type\":{}", quote(&part.part_type));
    if !part.text.is_empty() {
        out.push_str(&format!(",\"text\":{}", quote(&part.text)));
    }
    if let Some(image) = &part.image {
        out.push_str(",\"image\":{");
        let mut fields = Vec::new();
        if !image.mime_type.is_empty() {
            fields.push(format!("\"mime_type\":{}", quote(&image.mime_type)));
        }
        if !image.path.is_empty() {
            fields.push(format!("\"path\":{}", quote(&image.path)));
        }
        if !image.data.is_empty() {
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD.encode(&image.data);
            fields.push(format!("\"data\":\"{data}\""));
        }
        out.push_str(&fields.join(","));
        out.push('}');
    }
    out.push('}');
    out
}

/// A message without the fields that change on every call (signatures,
/// the provider's own IDs and statuses).
fn message_json(message: &Message) -> String {
    let mut out = format!(
        "{{\"role\":{},\"content\":{}",
        quote(&message.role),
        quote(&message.content)
    );
    if !message.content_parts.is_empty() {
        let parts: Vec<String> = message
            .content_parts
            .iter()
            .map(content_part_json)
            .collect();
        out.push_str(&format!(",\"content_parts\":[{}]", parts.join(",")));
    }
    if !message.reasoning_content.is_empty() {
        out.push_str(&format!(
            ",\"reasoning_content\":{}",
            quote(&message.reasoning_content)
        ));
    }
    if !message.tool_calls.is_empty() {
        let calls: Vec<String> = message
            .tool_calls
            .iter()
            .map(|call| {
                let mut call_out = String::from("{");
                if call.index != 0 {
                    call_out.push_str(&format!("\"index\":{},", call.index));
                }
                call_out.push_str(&format!(
                    "\"type\":{},\"function\":{{\"name\":{},\"arguments\":{}}}}}",
                    quote(&call.call_type),
                    quote(&call.function.name),
                    quote(&call.function.arguments)
                ));
                call_out
            })
            .collect();
        out.push_str(&format!(",\"tool_calls\":[{}]", calls.join(",")));
    }
    if !message.tool_call_id.is_empty() {
        out.push_str(&format!(
            ",\"tool_call_id\":{}",
            quote(&message.tool_call_id)
        ));
    }
    if !message.name.is_empty() {
        out.push_str(&format!(",\"name\":{}", quote(&message.name)));
    }
    out.push('}');
    out
}

/// Raw JSON as Go writes a `json.RawMessage`: no spaces outside strings and
/// the same escapes. `None` when the text is not valid JSON; an empty text is
/// not (Go writes `null` only for a missing message, which has no counterpart
/// here).
fn compact_raw(raw: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(raw).ok()?;
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_string {
            match ch {
                _ if escaped => {
                    escaped = false;
                    out.push(ch);
                }
                '\\' => {
                    escaped = true;
                    out.push(ch);
                }
                '"' => {
                    in_string = false;
                    out.push(ch);
                }
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                _ => out.push(ch),
            }
        } else if matches!(ch, ' ' | '\t' | '\n' | '\r') {
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    Some(out)
}

/// The hex SHA-256 key of the normalized request, or an empty string when
/// something cannot be encoded (such a request is not cached).
pub fn provider_cache_key(req: &CacheKeyRequest) -> String {
    let mut max_tokens = normalize_max_tokens(req.max_tokens);
    if req.requested_context_window_tokens > 0 || req.context_window_tokens > 0 {
        // Under a hard context budget a rounded limit could replay a longer
        // answer than the smaller request has room for.
        max_tokens = req.max_tokens;
    }
    let head = format!(
        "{{\"conversation_id\":{},\"model_id\":{},\"model_source\":{},\"mode\":{},\"thinking_effort\":{},\"stable_message_count\":{},\"max_tokens\":{},\"requested_context_window_tokens\":{},\"context_window_tokens\":{}}}",
        quote(req.conversation_id.trim()),
        quote(&req.model_id),
        quote(req.model_source.trim()),
        req.mode,
        quote(&req.thinking_effort),
        req.stable_message_count,
        max_tokens,
        req.requested_context_window_tokens,
        req.context_window_tokens
    );
    let messages: Vec<String> = req.messages.iter().map(message_json).collect();
    let stable = req.stable_message_count.clamp(0, messages.len() as i64) as usize;

    let mut hasher = Sha256::new();
    hasher.update(head.as_bytes());
    if stable > 0 {
        let encoded = format!("[{}]", messages[..stable].join(","));
        hasher.update(Sha256::digest(encoded.as_bytes()));
    }
    if stable < messages.len() {
        let encoded = format!("[{}]", messages[stable..].join(","));
        hasher.update(encoded.as_bytes());
    } else if messages.is_empty() {
        hasher.update(b"[]");
    }
    if !req.tools.is_empty() {
        let mut tools = Vec::new();
        for tool in &req.tools {
            match compact_raw(tool) {
                Some(text) => tools.push(text),
                None => return String::new(),
            }
        }
        let encoded = format!("[{}]", tools.join(","));
        hasher.update(Sha256::digest(encoded.as_bytes()));
    }
    if !req.request_body_override.is_empty() {
        let value = serde_json::Value::Object(req.request_body_override.clone());
        hasher.update(go_json::encode(&value).as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// One cached stream.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEntry<E> {
    pub events: Vec<E>,
    pub saved_input_tokens: i64,
    pub saved_output_tokens: i64,
    pub expires_at: Timestamp,
    /// Last hit; orders eviction and renews the time limit after a restart.
    pub last_access_at: Timestamp,
}

/// Settings read at every call, so changes apply at once.
#[derive(Debug, Clone, Copy)]
pub struct StoreSettings {
    pub ttl: Duration,
    pub persist: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskEntry<E> {
    #[serde(default = "Vec::new")]
    events: Vec<E>,
    saved_input_tokens: i64,
    saved_output_tokens: i64,
    expires_at: Timestamp,
    last_access_at: Timestamp,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskFile<E> {
    version: i64,
    saved_at: Timestamp,
    entries: std::collections::BTreeMap<String, DiskEntry<E>>,
}

#[derive(Deserialize)]
struct DiskVersion {
    version: i64,
}

/// A response cache with a time limit and least-recently-used eviction that
/// can be kept on disk. The caller flushes after [`SAVE_DEBOUNCE`] when
/// [`ResponseCacheStore::needs_flush`] says so.
pub struct ResponseCacheStore<E> {
    path: Option<PathBuf>,
    persist_active: bool,
    loaded: bool,
    dirty: bool,
    entries: HashMap<String, CacheEntry<E>>,
    /// Least recently used first.
    order: Vec<String>,
}

fn add(at: Timestamp, span: Duration) -> Timestamp {
    let span = time::Duration::try_from(span).unwrap_or(time::Duration::MAX);
    Timestamp(at.0.checked_add(span).unwrap_or(at.0))
}

impl<E: Clone + Serialize + DeserializeOwned> ResponseCacheStore<E> {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            persist_active: path.is_some(),
            path,
            loaded: false,
            dirty: false,
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keys from least to most recently used.
    pub fn order(&self) -> &[String] {
        &self.order
    }

    pub fn needs_flush(&self) -> bool {
        self.dirty && self.persist_active
    }

    /// Turning persistence off drops unsaved changes, so they are not written
    /// once it is turned on again.
    fn sync_persistence(&mut self, settings: &StoreSettings) {
        let want = self.path.is_some() && settings.persist;
        if self.persist_active && !want {
            self.dirty = false;
        }
        self.persist_active = want;
    }

    /// Loads the disk file once. The time limit counts from the last hit, so a
    /// longer limit keeps entries written under a shorter one.
    fn ensure_loaded(&mut self, now: Timestamp, settings: &StoreSettings) {
        if self.loaded || !self.persist_active {
            return;
        }
        self.loaded = true;
        let Some(path) = self.path.clone() else {
            return;
        };
        let loaded = load_from_disk::<E>(&path, now);
        if loaded.is_empty() {
            return;
        }
        for (key, mut entry) in loaded {
            if !settings.ttl.is_zero() && !entry.last_access_at.is_zero() {
                let renewed = add(entry.last_access_at, settings.ttl);
                if renewed > entry.expires_at {
                    entry.expires_at = renewed;
                }
            }
            if now > entry.expires_at {
                continue;
            }
            // An entry already in memory is newer than the disk copy.
            self.entries.entry(key).or_insert(entry);
        }
        let mut keys: Vec<String> = self.entries.keys().cloned().collect();
        keys.sort_by(|left, right| {
            let a = self.entries[left].last_access_at;
            let b = self.entries[right].last_access_at;
            // A missing time counts as the oldest.
            (!a.is_zero(), a, left).cmp(&(!b.is_zero(), b, right))
        });
        self.order = keys;
    }

    fn touch(&mut self, key: &str) {
        if let Some(index) = self.order.iter().position(|candidate| candidate == key) {
            self.order.remove(index);
        }
        self.order.push(key.to_string());
    }

    pub fn get(
        &mut self,
        key: &str,
        now: Timestamp,
        settings: &StoreSettings,
    ) -> Option<CacheEntry<E>> {
        self.sync_persistence(settings);
        self.ensure_loaded(now, settings);
        let expired = {
            let entry = self.entries.get(key)?;
            now > entry.expires_at
        };
        if expired {
            self.entries.remove(key);
            self.order.retain(|candidate| candidate != key);
            self.mark_dirty();
            return None;
        }
        self.entries.get_mut(key)?.last_access_at = now;
        self.touch(key);
        self.entries.get(key).cloned()
    }

    pub fn put(
        &mut self,
        key: &str,
        entry: CacheEntry<E>,
        max_entries: i64,
        now: Timestamp,
        settings: &StoreSettings,
    ) {
        let max_entries = if max_entries <= 0 {
            1
        } else {
            max_entries as usize
        };
        self.sync_persistence(settings);
        self.ensure_loaded(now, settings);
        if self.entries.contains_key(key) {
            // A rewritten entry is the most recent too.
            self.touch(key);
        } else {
            self.order.push(key.to_string());
        }
        self.entries.insert(key.to_string(), entry);
        while self.entries.len() > max_entries && !self.order.is_empty() {
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }
        self.mark_dirty();
    }

    fn mark_dirty(&mut self) {
        if self.persist_active {
            self.dirty = true;
        }
    }

    /// Writes the cache now. A failed write keeps it marked unsaved.
    pub fn flush(&mut self, now: Timestamp, settings: &StoreSettings) {
        self.sync_persistence(settings);
        if !self.dirty || !self.persist_active {
            return;
        }
        self.dirty = false;
        let Some(path) = self.path.clone() else {
            return;
        };
        if save_to_disk(&path, &self.entries, now).is_err() {
            self.dirty = true;
        }
    }
}

/// Reads the disk file; a missing or damaged file gives nothing. Expired and
/// empty entries are dropped.
pub fn load_from_disk<E: DeserializeOwned>(
    path: &std::path::Path,
    now: Timestamp,
) -> HashMap<String, CacheEntry<E>> {
    let Ok(raw) = std::fs::read(path) else {
        return HashMap::new();
    };
    match serde_json::from_slice::<DiskVersion>(&raw) {
        Ok(found) if found.version == DISK_FILE_VERSION => {}
        _ => return HashMap::new(),
    }
    let Ok(file) = serde_json::from_slice::<DiskFile<E>>(&raw) else {
        return HashMap::new();
    };
    file.entries
        .into_iter()
        .filter(|(_, disk)| now <= disk.expires_at && !disk.events.is_empty())
        .map(|(key, disk)| {
            (
                key,
                CacheEntry {
                    events: disk.events,
                    saved_input_tokens: disk.saved_input_tokens,
                    saved_output_tokens: disk.saved_output_tokens,
                    expires_at: disk.expires_at,
                    last_access_at: disk.last_access_at,
                },
            )
        })
        .collect()
}

/// Writes the cache through a temporary file, so a crash cannot damage it.
pub fn save_to_disk<E: Clone + Serialize>(
    path: &std::path::Path,
    entries: &HashMap<String, CacheEntry<E>>,
    now: Timestamp,
) -> Result<(), String> {
    let file = DiskFile {
        version: DISK_FILE_VERSION,
        saved_at: now,
        entries: entries
            .iter()
            .map(|(key, entry)| {
                (
                    key.clone(),
                    DiskEntry {
                        events: entry.events.clone(),
                        saved_input_tokens: entry.saved_input_tokens,
                        saved_output_tokens: entry.saved_output_tokens,
                        expires_at: entry.expires_at,
                        last_access_at: entry.last_access_at,
                    },
                )
            })
            .collect(),
    };
    let body = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    write_atomic(path, &body).map_err(|e| e.to_string())
}
