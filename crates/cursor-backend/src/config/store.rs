//! Loading and saving `config.yaml`.
//!
//! The file holds API keys, so it is written atomically and is readable by
//! the current user only.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_yaml_ng::{Mapping, Value};

use super::{Config, ConfigError, default_config, normalize};

#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    /// Whether a Grok Build profile exists, which turns on its chat picker
    /// for a user who never chose.
    has_grok_profile: bool,
    lock: Mutex<()>,
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let has_grok_profile = std::env::home_dir()
            .is_some_and(|home| home.join(".grok").join("build-desktop").is_dir());
        Self::with_grok_profile(path, has_grok_profile)
    }

    pub fn with_grok_profile(path: impl Into<PathBuf>, has_grok_profile: bool) -> Self {
        Self {
            path: path.into(),
            has_grok_profile,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the configuration, creating it when missing and rewriting it when
    /// normalization changed something worth keeping.
    pub fn load(&self) -> Result<Config, ConfigError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        restrict_permissions(&self.path);

        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut config = default_config();
                config.routing.grok_build_chat_picker = self.has_grok_profile;
                self.write(&config)?;
                return Ok(config);
            }
            Err(error) => return Err(ConfigError::new(format!("读取用户配置失败: {error}"))),
        };
        let parse_error =
            |error: serde_yaml_ng::Error| ConfigError::new(format!("解析用户配置失败: {error}"));
        // An empty file is a valid configuration with nothing set.
        let document: Value = serde_yaml_ng::from_str(&text).map_err(parse_error)?;
        let mut current: Config = if document.is_null() {
            Config::default()
        } else {
            serde_yaml_ng::from_str(&text).map_err(parse_error)?
        };
        let has = |key: &str| document.get(key).is_some();
        let has_nested =
            |parent: &str, key: &str| document.get(parent).and_then(|v| v.get(key)).is_some();

        let routing = &mut current.routing;
        if routing.grok_build_mode.is_empty()
            && routing.grok_build_profile.is_empty()
            && routing.grok_build_model_id.is_empty()
            && !has_nested("routing", "grokBuildChatPicker")
            && self.has_grok_profile
        {
            routing.grok_build_chat_picker = true;
        }
        // Settings that default to on must not be read as off when absent.
        if !has_nested("delegation", "enabled") {
            current.delegation.enabled = true;
        } else if !has_nested("delegation", "maxConcurrency") {
            current.delegation.max_concurrency = 4;
        }
        if !has_nested("billingQuery", "enabled") {
            current.billing_query.enabled = true;
        }

        let normalized = normalize(&current)?;
        let ids_changed = current.model_adapters.len() != normalized.model_adapters.len()
            || current
                .model_adapters
                .iter()
                .zip(&normalized.model_adapters)
                .any(|(before, after)| before.id.trim() != after.id);
        let timeout_changed = |key: &str, before: i64, after: i64| before != after && has(key);
        let persist = has("routing")
            || !has("backendListenAddr")
            || !has("proxyListenAddr")
            || current.backend_listen_addr != normalized.backend_listen_addr
            || current.proxy_listen_addr != normalized.proxy_listen_addr
            || timeout_changed(
                "providerStreamIdleTimeout",
                current.provider_stream_idle_timeout,
                normalized.provider_stream_idle_timeout,
            )
            || timeout_changed(
                "turnStaleTimeout",
                current.turn_stale_timeout,
                normalized.turn_stale_timeout,
            )
            || timeout_changed(
                "nativeDelegationProgressTimeout",
                current.native_delegation_progress_timeout,
                normalized.native_delegation_progress_timeout,
            )
            || ids_changed
            || current.delegation != normalized.delegation
            || current.mcp_trust_grants != normalized.mcp_trust_grants
            || !has_nested("billingQuery", "enabled");
        if persist {
            self.write(&normalized)?;
        }
        Ok(normalized)
    }

    /// Normalizes and writes a configuration, returning what was written.
    pub fn save(&self, config: &Config) -> Result<Config, ConfigError> {
        let normalized = normalize(config)?;
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.write(&normalized)?;
        Ok(normalized)
    }

    fn write(&self, config: &Config) -> Result<(), ConfigError> {
        let fail = |what: &str, error: &dyn std::fmt::Display| {
            ConfigError::new(format!("{what}: {error}"))
        };
        if let Some(directory) = self.path.parent() {
            create_private_dir(directory).map_err(|e| fail("创建用户配置目录失败", &e))?;
        }
        let text = to_yaml(config).map_err(|e| fail("序列化用户配置失败", &e))?;
        let mut temp = self.path.clone().into_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        write_private(&temp, text.as_bytes()).map_err(|e| fail("写入临时配置失败", &e))?;
        std::fs::rename(&temp, &self.path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            fail("保存用户配置失败", &error)
        })
    }
}

/// Renames mapping keys to their lower-cased form, the names Go gives the
/// fields of structs that declare no YAML tags.
fn lowercase_keys(value: &mut Value) {
    match value {
        Value::Mapping(mapping) => {
            let entries: Mapping = std::mem::take(mapping);
            for (key, mut child) in entries {
                lowercase_keys(&mut child);
                let key = match key {
                    Value::String(name) => Value::String(name.to_ascii_lowercase()),
                    other => other,
                };
                mapping.insert(key, child);
            }
        }
        Value::Sequence(items) => items.iter_mut().for_each(lowercase_keys),
        _ => {}
    }
}

fn to_yaml(config: &Config) -> Result<String, serde_yaml_ng::Error> {
    let mut document = serde_yaml_ng::to_value(config)?;
    if let Some(policy) = document
        .get_mut("routing")
        .and_then(|routing| routing.get_mut("policy"))
    {
        lowercase_keys(policy);
    }
    if let Some(Value::Sequence(adapters)) = document.get_mut("modelAdapters") {
        for adapter in adapters {
            if let Some(pricing) = adapter.get_mut("pricing") {
                lowercase_keys(pricing);
            }
        }
    }
    serde_yaml_ng::to_string(&document)
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    // The mode above only applies on creation; a leftover file keeps its own.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(data)?;
    file.sync_all()
}

/// Tightens files that early versions wrote world-readable. Best effort.
#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let restrict = |path: &Path, mode: u32| {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    };
    if let Some(directory) = path.parent().filter(|d| d.is_dir()) {
        restrict(directory, 0o700);
    }
    if path.is_file() {
        restrict(path, 0o600);
    }
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}
