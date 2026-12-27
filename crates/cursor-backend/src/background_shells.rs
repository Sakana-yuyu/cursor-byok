//! Live background shell registry powering `AwaitShell` (Go `await_shell_tool.go`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct BackgroundShellRecord {
    pub shell_id: String,
    pub command: String,
    pub working_directory: String,
    pub pid: Option<i64>,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub last_read_offset: usize,
    pub updated_at_ms: u128,
}

#[derive(Default)]
pub struct BackgroundShellRegistry {
    shells: Mutex<HashMap<String, BackgroundShellRecord>>,
}

impl BackgroundShellRegistry {
    pub fn register(&self, shell_id: &str, command: &str, working_directory: &str) {
        let mut guard = self.shells.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .entry(shell_id.to_string())
            .or_insert_with(|| BackgroundShellRecord {
                shell_id: shell_id.to_string(),
                ..Default::default()
            });
        if !command.is_empty() {
            entry.command = command.to_string();
        }
        if !working_directory.is_empty() {
            entry.working_directory = working_directory.to_string();
        }
        entry.updated_at_ms = now_ms();
    }

    pub fn append_output(&self, shell_id: &str, stdout_chunk: &str, stderr_chunk: &str) {
        let mut guard = self.shells.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .entry(shell_id.to_string())
            .or_insert_with(|| BackgroundShellRecord {
                shell_id: shell_id.to_string(),
                ..Default::default()
            });
        entry.stdout.push_str(stdout_chunk);
        entry.stderr.push_str(stderr_chunk);
        entry.updated_at_ms = now_ms();
    }

    pub fn mark_exited(&self, shell_id: &str, exit_code: i32) {
        let mut guard = self.shells.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(shell_id) {
            entry.exited = true;
            entry.exit_code = Some(exit_code);
            entry.updated_at_ms = now_ms();
        }
    }

    pub fn get(&self, shell_id: &str) -> Option<BackgroundShellRecord> {
        self.shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(shell_id)
            .cloned()
    }

    pub fn list(&self) -> Vec<BackgroundShellRecord> {
        self.shells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
