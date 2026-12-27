//! Mirror capture recorder (Go `internal/mitm/mirror.go`).
//!
//! Writes sanitized JSONL records of mirrored HTTP/HTTPS traffic to
//! `<history_root>/_debug/mirror/official.raw.jsonl`, redacting sensitive
//! authentication headers and capping body sizes.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use http::HeaderMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub const MIRROR_LOG_SUBDIR: &str = "_debug/mirror";
pub const MIRROR_LOG_FILENAME: &str = "official.raw.jsonl";
pub const MIRROR_TIMELINE_FILENAME: &str = "protocol.timeline.jsonl";
pub const MIRROR_BODY_MAX_BYTES: usize = 128 * 1024;
pub const MIRROR_RESPONSE_MAX_BYTES: usize = 1024 * 1024;

const SENSITIVE_HEADERS: [&str; 8] = [
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "new-api-user",
    "cookie",
    "set-cookie",
];

/// Dynamic mirror-capture settings read per request.
pub trait MirrorPolicy: Send + Sync + 'static {
    fn enabled(&self) -> bool;
    fn hosts(&self) -> Vec<String>;
    fn protocol_fidelity(&self) -> bool {
        false
    }
}

/// Summary status returned to the desktop UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorCaptureStatus {
    pub enabled: bool,
    pub protocol_fidelity: bool,
    pub hosts: Vec<String>,
    pub log_dir: String,
    pub raw_log_path: String,
    pub timeline_log_path: String,
    pub captured_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MirrorRecord {
    pub timestamp_ms: u128,
    pub method: String,
    pub url: String,
    pub host: String,
    pub status: u16,
    pub request_headers: BTreeMap<String, String>,
    pub response_headers: BTreeMap<String, String>,
    pub request_body_len: usize,
    pub request_body_truncated: bool,
    pub request_body_sha256: String,
    pub response_body_len: usize,
    pub response_body_truncated: bool,
    pub response_body_sha256: String,
}

/// Thread-safe JSONL recorder for mirrored traffic.
pub struct MirrorRecorder {
    log_dir: PathBuf,
    policy: Arc<dyn MirrorPolicy>,
    write_lock: Mutex<u64>,
}

impl MirrorRecorder {
    pub fn new(history_root: impl AsRef<Path>, policy: Arc<dyn MirrorPolicy>) -> Self {
        let log_dir = history_root.as_ref().join(MIRROR_LOG_SUBDIR);
        Self {
            log_dir,
            policy,
            write_lock: Mutex::new(0),
        }
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    pub fn raw_log_path(&self) -> PathBuf {
        self.log_dir.join(MIRROR_LOG_FILENAME)
    }

    pub fn timeline_log_path(&self) -> PathBuf {
        self.log_dir.join(MIRROR_TIMELINE_FILENAME)
    }

    /// Returns whether `host` (with optional `:port`) should be mirror-captured right now.
    pub fn should_capture_host(&self, host: &str) -> bool {
        if !self.policy.enabled() {
            return false;
        }
        let target = normalize_host(host);
        if target.is_empty() {
            return false;
        }
        self.policy
            .hosts()
            .iter()
            .map(|h| normalize_host(h))
            .any(|h| !h.is_empty() && h == target)
    }

    pub fn status(&self) -> MirrorCaptureStatus {
        let count = *self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        MirrorCaptureStatus {
            enabled: self.policy.enabled(),
            protocol_fidelity: self.policy.protocol_fidelity(),
            hosts: self.policy.hosts(),
            log_dir: self.log_dir.to_string_lossy().into_owned(),
            raw_log_path: self.raw_log_path().to_string_lossy().into_owned(),
            timeline_log_path: self.timeline_log_path().to_string_lossy().into_owned(),
            captured_count: count,
        }
    }

    /// Redacts sensitive headers and appends one JSONL line to `official.raw.jsonl`.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        method: &str,
        url: &str,
        host: &str,
        status: u16,
        req_headers: &HeaderMap,
        resp_headers: &HeaderMap,
        req_body: &[u8],
        resp_body: &[u8],
    ) -> std::io::Result<()> {
        let req_truncated = req_body.len() > MIRROR_BODY_MAX_BYTES;
        let resp_truncated = resp_body.len() > MIRROR_RESPONSE_MAX_BYTES;
        let req_slice = &req_body[..req_body.len().min(MIRROR_BODY_MAX_BYTES)];
        let resp_slice = &resp_body[..resp_body.len().min(MIRROR_RESPONSE_MAX_BYTES)];

        let record = MirrorRecord {
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            method: method.to_string(),
            url: url.to_string(),
            host: normalize_host(host),
            status,
            request_headers: redact_headers(req_headers),
            response_headers: redact_headers(resp_headers),
            request_body_len: req_body.len(),
            request_body_truncated: req_truncated,
            request_body_sha256: sha256_hex(req_slice),
            response_body_len: resp_body.len(),
            response_body_truncated: resp_truncated,
            response_body_sha256: sha256_hex(resp_slice),
        };

        let mut count = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(&self.log_dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.raw_log_path())?;
        let line = serde_json::to_string(&record)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(file, "{line}")?;
        *count += 1;
        if self.policy.protocol_fidelity() {
            let timeline_entry = serde_json::json!({
                "timestamp_ms": record.timestamp_ms,
                "method": record.method,
                "host": record.host,
                "url": record.url,
                "status": record.status,
                "request_bytes": record.request_body_len,
                "response_bytes": record.response_body_len,
            });
            if let Ok(mut tf) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.timeline_log_path())
            {
                let _ = writeln!(tf, "{timeline_entry}");
            }
        }
        Ok(())
    }
}

pub fn normalize_host(host: &str) -> String {
    let trimmed = host.trim().to_ascii_lowercase();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_string();
    }
    match trimmed.split_once(':') {
        Some((name, port)) if !port.contains(':') => name.to_string(),
        _ => trimmed,
    }
}

pub fn redact_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        let key = name.as_str().to_ascii_lowercase();
        if SENSITIVE_HEADERS.contains(&key.as_str()) {
            out.insert(key, "[redacted]".to_string());
        } else if let Ok(text) = value.to_str() {
            out.insert(key, text.to_string());
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
