//! Cloud native prompt fetch and local disk cache (Go `internal/backend/promptsync`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudPromptMeta {
    pub mode: String,
    pub source: String,
    #[serde(default)]
    pub token_count: i32,
    pub fetched_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct FetchResult {
    pub source: String,
    pub content: String,
    pub token_count: i32,
}

pub fn cache_dir(data_root: &Path) -> PathBuf {
    data_root.join("native-prompts")
}

pub fn cache_path(data_root: &Path, mode: &str) -> PathBuf {
    cache_dir(data_root).join(format!("{}.md", sanitize_mode(mode)))
}

pub fn meta_path(data_root: &Path, mode: &str) -> PathBuf {
    cache_dir(data_root).join(format!("{}.meta.json", sanitize_mode(mode)))
}

/// Saves a fetched prompt and its metadata atomically under `data_root/native-prompts/`.
pub fn save(data_root: &Path, mode: &str, result: &FetchResult) -> Result<(), String> {
    let mode = mode.trim();
    if mode.is_empty() || result.content.trim().is_empty() {
        return Err("save cloud prompt requires non-empty mode and content".into());
    }
    let dir = cache_dir(data_root);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::write(cache_path(data_root, mode), result.content.as_bytes()).map_err(|e| e.to_string())?;
    let meta = CloudPromptMeta {
        mode: mode.to_string(),
        source: result.source.trim().to_string(),
        token_count: result.token_count,
        fetched_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    };
    let raw = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    fs::write(meta_path(data_root, mode), raw).map_err(|e| e.to_string())
}

/// Loads a cached prompt if present.
pub fn load(data_root: &Path, mode: &str) -> Option<(String, Option<CloudPromptMeta>)> {
    let content = fs::read_to_string(cache_path(data_root, mode)).ok()?;
    let meta = fs::read(meta_path(data_root, mode))
        .ok()
        .and_then(|b| serde_json::from_slice::<CloudPromptMeta>(&b).ok());
    Some((content, meta))
}

/// Fetches a native prompt from `api2.cursor.sh` using the given Bearer authorization header.
pub async fn fetch_cloud_prompt(
    http: &reqwest::Client,
    authorization: &str,
    procedure: &str,
) -> Result<FetchResult, String> {
    let url = format!("https://api2.cursor.sh/aiserver.v1.AiService/{procedure}");
    let resp = http
        .post(&url)
        .header("authorization", authorization)
        .header("content-type", "application/json")
        .body("{}")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("fetch cloud prompt {procedure}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "cloud prompt {procedure} returned HTTP {}",
            resp.status()
        ));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let content = val
        .get("prompt")
        .or_else(|| val.get("content"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let token_count = val
        .get("tokenCount")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0) as i32;
    Ok(FetchResult {
        source: procedure.to_string(),
        content,
        token_count,
    })
}

fn sanitize_mode(mode: &str) -> String {
    mode.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}
