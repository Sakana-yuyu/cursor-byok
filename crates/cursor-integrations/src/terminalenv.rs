//! Terminal environment probe and configuration (Go `internal/terminalenv`).

use std::process::Command;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalDependencyStatus {
    pub name: String,
    pub installed: bool,
    pub version: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalEnvironmentStatus {
    pub os: String,
    pub shell: String,
    pub dependencies: Vec<TerminalDependencyStatus>,
}

pub fn probe_status() -> TerminalEnvironmentStatus {
    let shell = std::env::var("SHELL")
        .or_else(|_| std::env::var("COMSPEC"))
        .unwrap_or_default();
    let tools = ["git", "node", "python", "rg"];
    let dependencies = tools
        .into_iter()
        .map(|name| {
            let out = Command::new(name).arg("--version").output().ok();
            let (installed, version) = match out {
                Some(o) if o.status.success() => (
                    true,
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                ),
                _ => (false, String::new()),
            };
            TerminalDependencyStatus {
                name: name.to_string(),
                installed,
                version,
                path: String::new(),
            }
        })
        .collect();
    TerminalEnvironmentStatus {
        os: std::env::consts::OS.to_string(),
        shell,
        dependencies,
    }
}
