//! The Shell circuit breaker: after a turn has had the same shell command
//! turned down twice, Shell is off for the rest of that turn.
//!
//! The state is never kept anywhere. It is read back from the metadata
//! entries the turn has already written, so it survives a restart and every
//! decision here is a function of those entries.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::history::HistoryEntry;

/// How many times Shell is turned away once the circuit is open before the
/// provider loop is stopped.
pub const LOCAL_BLOCK_LIMIT: i64 = 1;
/// How many times one command may be turned down in a turn before the
/// circuit opens.
pub const FINGERPRINT_OPEN_LIMIT: i64 = 2;
/// The rejections that count towards opening the circuit, and that a
/// success wipes.
pub const FINGERPRINT_CLASSES: [&str; 3] = ["permission", "policy", "capability"];
/// The longest rejection reason kept, in bytes.
const MAX_REASON_BYTES: usize = 512;

/// The sha256 of the trimmed text in hex, or nothing for an empty text.
pub fn content_hash(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// What identifies a rejection: the tool, the command, the directory and why.
pub fn fingerprint(command_hash: &str, cwd_hash: &str, error_class: &str) -> String {
    content_hash(&["Shell", command_hash, cwd_hash, error_class.trim()].join("\0"))
}

/// Why a shell command was turned down, as one of four classes.
pub fn classify(reason: &str) -> &'static str {
    let reason = reason.trim().to_lowercase();
    if reason.contains("permission") || reason.contains("denied") {
        "permission"
    } else if reason.contains("parse") || reason.contains("syntax") {
        "command_parse"
    } else if reason.contains("skip") {
        "capability"
    } else {
        "policy"
    }
}

/// Go lowers each character on its own, and maps `İ` to a plain `i`.
pub(crate) fn lower(text: &str) -> String {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// A rejection reason with anything that looks like a credential blanked,
/// and cut to a size the history can keep.
pub fn sanitize_reason(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut words: Vec<String> = trimmed.split_whitespace().map(str::to_owned).collect();
    let mut redact_following = 0;
    for word in &mut words {
        if redact_following > 0 {
            *word = "[redacted]".into();
            redact_following -= 1;
            continue;
        }
        let normalized = lower(word);
        if normalized.starts_with("authorization:") {
            *word = "[redacted]".into();
            redact_following = 2;
        } else if normalized == "bearer" {
            *word = "[redacted]".into();
            redact_following = 1;
        } else if normalized.starts_with("bearer") || normalized.starts_with("sk-") {
            *word = "[redacted]".into();
        } else if ["api_key=", "apikey=", "token=", "secret=", "password="]
            .iter()
            .any(|key| normalized.contains(key))
            && let Some(separator) = word.find('=')
        {
            word.truncate(separator + 1);
            word.push_str("[redacted]");
        }
    }
    let result = words.join(" ");
    if result.len() <= MAX_REASON_BYTES {
        return result;
    }
    let mut end = MAX_REASON_BYTES - "…".len();
    while !result.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &result[..end])
}

/// The hashes a shell call is recognised by: its command, its whole
/// arguments, and its directory.
pub fn invocation_hashes(args_json: &str) -> (String, String, String) {
    let args = match serde_json::from_str::<Value>(args_json) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let command = read_string(&args, &["command"]);
    let cwd = read_string(&args, &["working_directory", "workingDirectory"]);
    let command = lower(&command.split_whitespace().collect::<Vec<_>>().join(" "));
    let cwd = lower(&cwd.trim().replace('\\', "/"));
    (
        content_hash(&command),
        content_hash(args_json),
        content_hash(&cwd),
    )
}

/// The first of the keys that holds a string. Callers trim what they use.
fn read_string(args: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(text)) = args.get(*key) {
            return text.clone();
        }
    }
    String::new()
}

/// What Go's `fmt.Sprint` makes of a decoded JSON value.
fn sprint(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "<nil>".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => sprint_float(number.as_f64().unwrap_or(0.0)),
        Some(Value::Array(items)) => {
            let items: Vec<String> = items.iter().map(|item| sprint(Some(item))).collect();
            format!("[{}]", items.join(" "))
        }
        Some(Value::Object(map)) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let items: Vec<String> = keys
                .iter()
                .map(|key| format!("{key}:{}", sprint(map.get(*key))))
                .collect();
            format!("map[{}]", items.join(" "))
        }
    }
}

/// `%v` of a float64: the shortest digits, in exponent form once the
/// exponent is below -4 or reaches 6.
pub(crate) fn sprint_float(number: f64) -> String {
    let scientific = format!("{number:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..6).contains(&exponent) {
        return number.to_string();
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.abs())
}

/// What the turn's entries say about Shell so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Circuit {
    pub open: bool,
    pub rejection_class: String,
    pub reason: String,
    pub parse_rejections: i64,
    pub local_blocks: i64,
    pub fingerprint_hits: BTreeMap<String, i64>,
}

impl Circuit {
    /// Replay the metadata the turn has written.
    pub fn replay(entries: &[HistoryEntry], turn_seq: i64) -> Self {
        let mut state = Self::default();
        for entry in entries {
            if entry.turn_seq != turn_seq || entry.kind.trim() != "metadata" {
                continue;
            }
            let Some(payload) = entry.payload.as_ref() else {
                continue;
            };
            let Some((kind, value)) = decode(payload.get()) else {
                continue;
            };
            state.apply(kind.trim(), &value);
        }
        state
    }

    fn apply(&mut self, kind: &str, value: &Map<String, Value>) {
        let field = |key: &str| sprint(value.get(key)).trim().to_owned();
        match kind {
            "shell_rejection_fingerprint" => {
                let fingerprint = field("fingerprint");
                if !fingerprint.is_empty() && fingerprint != "<nil>" {
                    *self.fingerprint_hits.entry(fingerprint).or_default() += 1;
                }
                if field("rejection_class") == "command_parse" {
                    self.parse_rejections += 1;
                }
            }
            "shell_circuit_parse_reset" => self.parse_rejections = 0,
            "shell_circuit_fingerprint_reset" => {
                let (command_hash, cwd_hash) = (field("command_hash"), field("cwd_hash"));
                for class in FINGERPRINT_CLASSES {
                    self.fingerprint_hits
                        .remove(&fingerprint(&command_hash, &cwd_hash, class));
                }
            }
            "shell_circuit_open" => {
                self.open = true;
                self.rejection_class = field("rejection_class");
                self.reason = field("rejected_reason");
            }
            "shell_circuit_local_block" => self.local_blocks += 1,
            _ => {}
        }
    }

    /// Whether a rejection of this class may open the circuit. A command
    /// that would not parse says nothing about Shell itself.
    pub fn may_open(&self, rejection_class: &str) -> bool {
        !self.open && !rejection_class.trim().is_empty() && rejection_class != "command_parse"
    }

    /// How often the command has been turned down for a reason that counts.
    pub fn hits_for(&self, command_hash: &str, cwd_hash: &str) -> i64 {
        FINGERPRINT_CLASSES
            .iter()
            .map(|class| {
                let key = fingerprint(command_hash, cwd_hash, class);
                self.fingerprint_hits.get(&key).copied().unwrap_or(0)
            })
            .sum()
    }
}

/// The type and value of a metadata payload, if Go would have read it.
fn decode(raw: &str) -> Option<(String, Map<String, Value>)> {
    let Value::Object(mut payload) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    // A type that is not text matches no event, as it does in Go.
    let kind = match payload.remove("type") {
        Some(Value::String(text)) => text,
        _ => String::new(),
    };
    let value = match payload.remove("value") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map,
        Some(_) => return None,
    };
    Some((kind, value))
}

/// What one more rejection of a command leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub fingerprint: String,
    /// How many times this exact rejection has now been seen.
    pub count: i64,
    /// The circuit opens with this rejection.
    pub opens: bool,
    /// How many parse rejections there have been, this one included.
    pub parse_rejections: i64,
}

/// Count a rejection and decide whether it opens the circuit.
pub fn assess(
    circuit: &Circuit,
    command_hash: &str,
    cwd_hash: &str,
    rejection_class: &str,
) -> Rejection {
    let fingerprint = fingerprint(command_hash, cwd_hash, rejection_class);
    let count = circuit
        .fingerprint_hits
        .get(&fingerprint)
        .copied()
        .unwrap_or(0)
        + 1;
    Rejection {
        opens: circuit.may_open(rejection_class) && count >= FINGERPRINT_OPEN_LIMIT,
        parse_rejections: circuit.parse_rejections + i64::from(rejection_class == "command_parse"),
        fingerprint,
        count,
    }
}

/// What a command that went through leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Success {
    /// Earlier rejections of the command to wipe, if there were any.
    pub reset_hits: Option<i64>,
    /// Parse rejections to wipe, if there were any.
    pub reset_parse: Option<i64>,
}

/// Forget what a success makes irrelevant. An open circuit stays open.
pub fn success(circuit: &Circuit, command_hash: &str, cwd_hash: &str) -> Success {
    if circuit.open {
        return Success {
            reset_hits: None,
            reset_parse: None,
        };
    }
    let hits = circuit.hits_for(command_hash, cwd_hash);
    Success {
        reset_hits: (hits > 0).then_some(hits),
        reset_parse: (circuit.parse_rejections > 0).then_some(circuit.parse_rejections),
    }
}

/// What Shell is told once the circuit is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalBlock {
    pub block_count: i64,
    pub message: String,
    /// The model has been told enough times: stop the provider loop.
    pub stop_provider: bool,
}

/// Turn a Shell call away because the circuit is open.
pub fn local_block(circuit: &Circuit) -> LocalBlock {
    let block_count = circuit.local_blocks + 1;
    LocalBlock {
        block_count,
        message: format!(
            "Shell is unavailable for the rest of this turn after a {} rejection; use a non-Shell tool or finish with the blocker",
            circuit.rejection_class
        ),
        stop_provider: block_count >= LOCAL_BLOCK_LIMIT,
    }
}

/// How a shell call ended, as far as the circuit cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal<'a> {
    LegacySuccess,
    LegacyFailure,
    LegacyTimeout,
    LegacySpawnError,
    LegacyUnknown,
    /// The client turned the command down; `None` when it said nothing.
    LegacyRejected(Option<&'a str>),
    LegacyPermissionDenied(Option<&'a str>),
    /// The command exited with this code, or the exit carried nothing.
    StreamExit(Option<i32>),
    StreamRejected(Option<&'a str>),
    StreamPermissionDenied(Option<&'a str>),
    StreamBackgrounded,
    StreamUnknown,
    /// The client sent no shell result at all.
    Missing,
}

impl Terminal<'_> {
    pub fn succeeded(&self) -> bool {
        matches!(self, Self::LegacySuccess | Self::StreamExit(Some(0)))
    }

    /// The reason and the class of a rejection, or `None` when the command
    /// was not turned down.
    pub fn rejection(&self) -> Option<(String, &'static str)> {
        match *self {
            Self::LegacyRejected(Some(reason)) | Self::StreamRejected(Some(reason)) => {
                Some((reason.to_owned(), classify(reason)))
            }
            Self::LegacyPermissionDenied(Some(error))
            | Self::StreamPermissionDenied(Some(error)) => Some((error.to_owned(), "permission")),
            _ => None,
        }
    }

    /// The name recorded for how the call ended.
    pub fn variant(&self) -> &'static str {
        match self {
            Self::LegacyRejected(_) => "legacy_rejected",
            Self::LegacyPermissionDenied(_) => "legacy_permission_denied",
            Self::LegacySuccess => "legacy_success",
            Self::LegacyFailure => "legacy_failure",
            Self::LegacyTimeout => "legacy_timeout",
            Self::LegacySpawnError => "legacy_spawn_error",
            Self::LegacyUnknown => "legacy_unknown",
            Self::StreamExit(_) => "stream_exit",
            Self::StreamRejected(_) => "stream_rejected",
            Self::StreamPermissionDenied(_) => "stream_permission_denied",
            Self::StreamBackgrounded => "stream_backgrounded",
            Self::StreamUnknown => "stream_unknown",
            Self::Missing => "synthetic_protocol_error",
        }
    }
}
