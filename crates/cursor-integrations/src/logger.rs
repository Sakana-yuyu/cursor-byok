//! Structured ring-buffer + file logger and log export (Go `internal/logger`).

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RING_LINES: usize = 4000;

struct LoggerState {
    log_dir: Option<PathBuf>,
    ring: VecDeque<String>,
}

static LOGGER: OnceLock<Mutex<LoggerState>> = OnceLock::new();

fn state() -> &'static Mutex<LoggerState> {
    LOGGER.get_or_init(|| {
        Mutex::new(LoggerState {
            log_dir: None,
            ring: VecDeque::with_capacity(MAX_RING_LINES),
        })
    })
}

pub fn init(log_dir: impl Into<PathBuf>) {
    let dir = log_dir.into();
    let _ = fs::create_dir_all(&dir);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.log_dir = Some(dir);
}

pub fn log(level: &str, message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{ts}] [{level}] {message}");
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    if guard.ring.len() >= MAX_RING_LINES {
        guard.ring.pop_front();
    }
    guard.ring.push_back(line.clone());
    if let Some(dir) = &guard.log_dir {
        let path = dir.join("app.log");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

pub fn info(message: &str) {
    log("INFO", message);
}

pub fn warn(message: &str) {
    log("WARN", message);
}

pub fn error(message: &str) {
    log("ERROR", message);
}

/// Exports recent log lines to `dest_path` and returns the destination path.
pub fn export_logs(dest_path: &Path) -> std::io::Result<PathBuf> {
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lines: Vec<String> = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        guard.ring.iter().cloned().collect()
    };
    fs::write(dest_path, lines.join("\n"))?;
    Ok(dest_path.to_path_buf())
}
