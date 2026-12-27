//! The app's data directory layout (Go `internal/appdata`).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const APP_DIR_NAME: &str = ".cursor-local-assistant-v2";
const RUST_DIR_NAME: &str = ".cursor-byok-rust";
const LEGACY_APP_DIR_NAME: &str = ".cursor-local-assistant";

/// Environment variable that relocates the whole data directory.
pub const ROOT_DIR_ENV_VAR: &str = "CURSOR_BYOK_HOME";

/// Every path the app keeps state in, rooted at one home directory.
///
/// The root is a value rather than a global so tests and parallel instances can
/// never touch the user's real data by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    home: PathBuf,
    isolated: bool,
}

impl AppPaths {
    pub fn under(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            isolated: false,
        }
    }

    /// 并行安装时，桌面端与命令行工具共用独立目录，不改动原版数据。
    pub fn isolated(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            isolated: true,
        }
    }

    /// `CURSOR_BYOK_HOME` if set, otherwise the user's home directory.
    pub fn from_env() -> Self {
        std::env::var_os(ROOT_DIR_ENV_VAR)
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(Self::under)
            .unwrap_or_else(|| Self::isolated(std::env::home_dir().unwrap_or_default()))
    }

    pub fn root(&self) -> PathBuf {
        self.home.join(if self.isolated {
            RUST_DIR_NAME
        } else {
            APP_DIR_NAME
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.root().join("config.yaml")
    }

    pub fn av_exclusion_state_file(&self) -> PathBuf {
        self.root().join("av-exclusion-state.json")
    }

    pub fn desktop_settings_file(&self) -> PathBuf {
        self.root().join("desktop-settings.json")
    }

    pub fn data_root(&self) -> PathBuf {
        self.root().join("data")
    }

    pub fn model_adapter_test_results_file(&self) -> PathBuf {
        self.data_root().join("model-adapter-test-results.json")
    }

    pub fn history_root(&self) -> PathBuf {
        self.root().join("history")
    }

    pub fn usage_file(&self) -> PathBuf {
        self.history_root().join("usage.json")
    }

    pub fn ads_root(&self) -> PathBuf {
        self.data_root().join("ads")
    }

    pub fn codebase_index_root(&self) -> PathBuf {
        self.data_root().join("codebase-index")
    }

    pub fn docs_index_root(&self) -> PathBuf {
        self.data_root().join("docs-index")
    }

    pub fn rules_root(&self) -> PathBuf {
        self.root().join("rules")
    }

    pub fn skills_root(&self) -> PathBuf {
        self.root().join("skills")
    }

    pub fn logs_root(&self) -> PathBuf {
        self.root().join("logs")
    }

    pub fn ca_cert_file(&self) -> PathBuf {
        self.data_root().join("ca.crt")
    }

    pub fn ca_key_file(&self) -> PathBuf {
        self.data_root().join("ca.key")
    }

    /// Migrates the legacy directory, then creates the directory layout.
    pub fn ensure(&self) -> io::Result<()> {
        if !self.isolated && !self.root().exists() {
            self.migrate_legacy();
        }
        for dir in [
            self.root(),
            self.data_root(),
            self.history_root(),
            self.rules_root(),
            self.logs_root(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// 仅在指定的兼容目录首次初始化时复制配置与规则，保留旧版所有文件。
    fn migrate_legacy(&self) {
        let legacy = self.home.join(LEGACY_APP_DIR_NAME);
        if !legacy.is_dir() {
            return;
        }
        let copied = copy_file(&legacy.join("config.yaml"), &self.config_file())
            .and_then(|()| copy_tree(&legacy.join("rules"), &self.rules_root()));
        if let Err(error) = copied {
            tracing::warn!(%error, "复制旧版数据目录失败");
        }
    }

    /// Native desktop preferences; defaults when the file does not exist.
    pub fn load_desktop_settings(&self) -> io::Result<DesktopSettings> {
        match fs::read(self.desktop_settings_file()) {
            Ok(data) => serde_json::from_slice(&data).map_err(io::Error::from),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DesktopSettings::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save_desktop_settings(&self, settings: DesktopSettings) -> io::Result<()> {
        fs::create_dir_all(self.root())?;
        let mut data = serde_json::to_vec_pretty(&settings)?;
        data.push(b'\n');
        let target = self.desktop_settings_file();
        let temp = target.with_extension("json.tmp");
        fs::write(&temp, data)?;
        fs::rename(temp, target)
    }
}

/// Native desktop startup preferences.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DesktopSettings {
    pub silent_start: bool,
}

/// Copies a regular file; a missing source is not an error.
fn copy_file(source: &Path, target: &Path) -> io::Result<()> {
    if !source.is_file() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, target).map(drop)
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else {
            copy_file(&entry.path(), &destination)?;
        }
    }
    Ok(())
}
