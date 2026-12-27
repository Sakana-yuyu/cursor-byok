//! Application release check & semver comparison (Go `internal/updater`).

use std::cmp::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterState {
    pub status: String,
    pub current_version: String,
    pub latest_version: String,
    pub release_notes: String,
    pub download_url: String,
    pub error: String,
}

fn parse_version(s: &str) -> Option<semver::Version> {
    let value = s.trim();
    semver::Version::parse(value.strip_prefix(['v', 'V']).unwrap_or(value)).ok()
}

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    match (parse_version(a), parse_version(b)) {
        (Some(a), Some(b)) => a.cmp_precedence(&b),
        _ => Ordering::Equal,
    }
}

fn invalid_release(current_version: &str) -> UpdaterState {
    UpdaterState {
        status: "error".into(),
        error: "无法读取 GitHub 发布版本，请稍后重试".into(),
        ..idle_state(current_version)
    }
}

pub fn idle_state(current_version: &str) -> UpdaterState {
    UpdaterState {
        status: "idle".into(),
        current_version: current_version.to_string(),
        ..Default::default()
    }
}

/// Checks GitHub Releases API for a newer version of `owner_repo` (e.g. `Sakana-yuyu/cursor-byok`).
pub async fn check_for_updates(
    http: &reqwest::Client,
    current_version: &str,
    owner_repo: &str,
) -> UpdaterState {
    let url = format!("https://api.github.com/repos/{owner_repo}/releases/latest");
    let resp = http
        .get(&url)
        .header("user-agent", format!("cursor-byok/{current_version}"))
        .header("accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let Ok(bytes) = r.bytes().await else {
                return invalid_release(current_version);
            };
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                return invalid_release(current_version);
            };
            let latest = v
                .get("tag_name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if parse_version(&latest).is_none() || parse_version(current_version).is_none() {
                return invalid_release(current_version);
            }
            let notes = v
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let html_url = v
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let status = if compare_semver(&latest, current_version) == Ordering::Greater {
                "available"
            } else {
                "up_to_date"
            };
            UpdaterState {
                status: status.into(),
                current_version: current_version.to_string(),
                latest_version: latest,
                release_notes: notes,
                download_url: html_url,
                error: String::new(),
            }
        }
        Ok(r) => UpdaterState {
            status: "error".into(),
            current_version: current_version.to_string(),
            error: format!("检查 GitHub 发布版本失败，HTTP {}", r.status().as_u16()),
            ..Default::default()
        },
        Err(err) => UpdaterState {
            status: "error".into(),
            current_version: current_version.to_string(),
            error: err.to_string(),
            ..Default::default()
        },
    }
}

/// Downloads a release installer asset to `dest_path`.
pub async fn download_release_asset(
    http: &reqwest::Client,
    download_url: &str,
    dest_path: &std::path::Path,
) -> Result<usize, String> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let resp = http
        .get(download_url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|e| format!("download release failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download returned HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    std::fs::write(dest_path, &bytes).map_err(|e| e.to_string())?;
    Ok(bytes.len())
}
