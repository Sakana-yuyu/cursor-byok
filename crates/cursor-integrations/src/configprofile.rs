//! Named configuration profiles: save, preview, apply, export, import (Go `internal/configprofile`).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use cursor_backend::config::Config;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub config: Config,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigProfileSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model_adapter_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileApplyTicket {
    pub confirmation_token: String,
    pub profile_id: String,
    pub profile_name: String,
}

pub struct ProfileStore {
    dir: PathBuf,
    pending_apply: Mutex<HashMap<String, String>>,
}

impl ProfileStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            pending_apply: Mutex::new(HashMap::new()),
        }
    }

    pub fn list(&self) -> Vec<ConfigProfileSummary> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = fs::read(entry.path())
                && let Ok(p) = serde_json::from_slice::<ConfigProfile>(&bytes)
            {
                out.push(summarize(&p));
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        out
    }

    pub fn save_current(
        &self,
        name: &str,
        description: &str,
        config: Config,
    ) -> Result<ConfigProfileSummary, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("profile name is required".into());
        }
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let now = now_secs();
        let id = format!("prof-{}", random_hex(6));
        let profile = ConfigProfile {
            id: id.clone(),
            name: trimmed.to_string(),
            description: description.trim().to_string(),
            created_at: now,
            updated_at: now,
            config,
        };
        let path = self.dir.join(format!("{id}.json"));
        let bytes = serde_json::to_vec_pretty(&profile).map_err(|e| e.to_string())?;
        fs::write(path, bytes).map_err(|e| e.to_string())?;
        Ok(summarize(&profile))
    }

    pub fn get(&self, id: &str) -> Result<ConfigProfile, String> {
        let path = self.dir.join(format!("{}.json", sanitize_id(id)));
        let bytes = fs::read(&path).map_err(|e| format!("profile not found: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let path = self.dir.join(format!("{}.json", sanitize_id(id)));
        if path.exists() {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn prepare_apply(&self, id: &str) -> Result<ProfileApplyTicket, String> {
        let profile = self.get(id)?;
        let token = format!("apply-{}", random_hex(10));
        self.pending_apply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), profile.id.clone());
        Ok(ProfileApplyTicket {
            confirmation_token: token,
            profile_id: profile.id,
            profile_name: profile.name,
        })
    }

    pub fn take_apply_profile(&self, token: &str) -> Result<ConfigProfile, String> {
        let id = self
            .pending_apply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token)
            .ok_or_else(|| "invalid or expired confirmation token".to_string())?;
        self.get(&id)
    }

    pub fn export_json(&self, id: &str) -> Result<String, String> {
        let profile = self.get(id)?;
        serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())
    }

    pub fn import_json(&self, raw: &str) -> Result<ConfigProfileSummary, String> {
        let profile: ConfigProfile = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        self.save_current(&profile.name, &profile.description, profile.config)
    }
}

fn summarize(p: &ConfigProfile) -> ConfigProfileSummary {
    ConfigProfileSummary {
        id: p.id.clone(),
        name: p.name.clone(),
        description: p.description.clone(),
        created_at: p.created_at,
        updated_at: p.updated_at,
        model_adapter_count: p.config.model_adapters.len(),
    }
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}
