//! Unified CLI utility (replaces Go `cmd/sync-bundled-skills`, `cmd/sync-tool-catalog`,
//! `cmd/cursor-capability-scan`, and headless backend runner).

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;

use cursor_backend::config::{ConfigManager, Store as ConfigStore};
use cursor_backend::server::BackendHost;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");

    match cmd {
        "sync-bundled-skills" => {
            let target = args.get(2).map(PathBuf::from).unwrap_or_else(|| {
                cursor_platform::appdata::AppPaths::from_env()
                    .root()
                    .join("skills")
            });
            let result = cursor_core::skills::sync_to_cursor_skills_dir(
                target.to_string_lossy().into_owned(),
            )?;
            println!(
                "synced bundled skills to {}: {}",
                target.display(),
                serde_json::to_string(&result)?
            );
        }
        "capability-scan" => {
            let status = cursor_integrations::terminalenv::probe_status();
            let cursor_path = cursor_integrations::cursor::detect_cursor_path();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "os": status.os,
                    "shell": status.shell,
                    "cursorPath": cursor_path.map(|p| p.to_string_lossy().into_owned()),
                    "grokBuildProfile": cursor_integrations::cursor::has_grok_build_profile(),
                    "dependencies": status.dependencies,
                }))?
            );
        }
        "debug-report" => {
            let home = cursor_platform::appdata::AppPaths::from_env().root();
            let configs = ConfigManager::new(ConfigStore::new(home.join("config.yaml")))?;
            let report = cursor_integrations::debugreport::build_report(
                env!("CARGO_PKG_VERSION"),
                &configs.current(),
                &home.join("history").join("usage.json"),
            );
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        "fetch-native-prompt" => {
            let mode = args.get(2).map(String::as_str).unwrap_or("agent");
            let data_root = cursor_platform::appdata::AppPaths::from_env().data_root();
            if let Some((content, meta)) = cursor_backend::promptsync::load(&data_root, mode) {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "mode": mode,
                        "cached": true,
                        "bytes": content.len(),
                        "meta": meta,
                    }))?
                );
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "mode": mode,
                        "cached": false,
                    }))?
                );
            }
        }
        "serve-backend" => {
            let home = cursor_platform::appdata::AppPaths::from_env().root();
            let configs = Arc::new(ConfigManager::new(ConfigStore::new(
                home.join("config.yaml"),
            ))?);
            let host = BackendHost::new(home.join("history"), configs, None)?;
            let addr = host.start().await?;
            println!("cursor-byok backend listening on http://{addr}");
            let _ = tokio::signal::ctrl_c().await;
            host.stop().await;
        }
        _ => {
            println!(
                "cursor-byok-cli subcommands:\n  sync-bundled-skills [dir]\n  capability-scan\n  debug-report\n  fetch-native-prompt [mode]\n  serve-backend"
            );
        }
    }
    Ok(())
}
