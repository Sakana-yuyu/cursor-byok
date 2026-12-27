//! Windows Defender exclusion state tracking.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefenderExclusionState {
    pub supported: bool,
    pub dismissed: bool,
    pub excluded: bool,
    pub message: String,
}

pub struct DefenderTracker {
    state: RwLock<DefenderExclusionState>,
}

impl Default for DefenderTracker {
    fn default() -> Self {
        Self {
            state: RwLock::new(DefenderExclusionState {
                supported: cfg!(target_os = "windows"),
                dismissed: false,
                excluded: false,
                message: String::new(),
            }),
        }
    }
}

impl DefenderTracker {
    pub fn state(&self) -> DefenderExclusionState {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn dismiss(&self) -> DefenderExclusionState {
        let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
        s.dismissed = true;
        s.clone()
    }

    /// Attempts to register `target_dir` in Windows Defender exclusions via PowerShell.
    pub fn offer_exclusion(&self, target_dir: &std::path::Path) -> DefenderExclusionState {
        #[cfg(target_os = "windows")]
        {
            let escaped = target_dir.to_string_lossy().replace('\'', "''");
            let script = format!("Add-MpPreference -ExclusionPath '{escaped}'");
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .output();
            let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
            match out {
                Ok(o) if o.status.success() => {
                    s.excluded = true;
                    s.message = "已添加 Windows Defender 排除项".into();
                }
                Ok(o) => {
                    s.message = String::from_utf8_lossy(&o.stderr).trim().to_string();
                }
                Err(e) => {
                    s.message = e.to_string();
                }
            }
            s.clone()
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = target_dir;
            self.state()
        }
    }
}
