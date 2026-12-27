//! Ad manifest runtime state & asset cache (Go `internal/ads`).

use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

pub const ROUTE_PREFIX: &str = "/ads";
pub const EVENT_UPDATED: &str = "ads:updated";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdRuntime {
    pub enabled: bool,
    pub items: Vec<serde_json::Value>,
    pub updated_at: i64,
}

pub struct AdService {
    store_root: PathBuf,
    runtime: RwLock<AdRuntime>,
}

impl AdService {
    pub fn new(store_root: impl Into<PathBuf>) -> Self {
        Self {
            store_root: store_root.into(),
            runtime: RwLock::new(AdRuntime::default()),
        }
    }

    pub fn store_root(&self) -> &PathBuf {
        &self.store_root
    }

    pub fn get_runtime(&self) -> AdRuntime {
        self.runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_runtime(&self, next: AdRuntime) {
        *self.runtime.write().unwrap_or_else(|e| e.into_inner()) = next;
    }

    /// Fetches a remote ad manifest JSON and updates the cached runtime snapshot.
    pub async fn refresh_from_url(
        &self,
        http: &reqwest::Client,
        manifest_url: &str,
    ) -> Result<AdRuntime, String> {
        let resp = http
            .get(manifest_url)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("fetch ads manifest failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("ads manifest returned HTTP {}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let next: AdRuntime = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        self.set_runtime(next.clone());
        Ok(next)
    }
}
