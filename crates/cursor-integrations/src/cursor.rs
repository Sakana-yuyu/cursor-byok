//! 客户端安装识别、独立进程启动与设备标识。

#[cfg(all(test, windows))]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use sha2::{Digest as _, Sha256};

#[cfg(windows)]
use cursor_grok_windows::request_editor_close as close_editor;

#[cfg(windows)]
fn from_search_path(search: &std::ffi::OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(search).filter(|p| p.is_absolute()) {
        // 3.36 的两个命令都在 resources/app/bin，直接定位安装目录，绝不执行脚本。
        if (dir.join("grok-build.cmd").is_file() || dir.join("cursor.cmd").is_file())
            && dir.ends_with("resources/app/bin")
            && let Some(root) = dir.ancestors().nth(3)
        {
            let exe = root.join("Cursor.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
        let exe = dir.join("Cursor.exe");
        if exe.is_file() && exe.parent()?.join("resources/app/product.json").is_file() {
            return Some(exe);
        }
    }
    None
}

#[cfg(windows)]
fn from_registry() -> Option<PathBuf> {
    use winreg::{RegKey, enums::*};
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let root = RegKey::predef(hive);
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Ok(list) = root.open_subkey_with_flags(
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
                KEY_READ | view,
            ) else {
                continue;
            };
            for name in list.enum_keys().flatten() {
                let Ok(key) = list.open_subkey(name) else {
                    continue;
                };
                let Ok(title) = key.get_value::<String, _>("DisplayName") else {
                    continue;
                };
                if !matches!(
                    title.trim().to_ascii_lowercase().as_str(),
                    "cursor" | "cursor (user)" | "grok build"
                ) {
                    continue;
                }
                if let Ok(location) = key.get_value::<String, _>("InstallLocation") {
                    let exe = PathBuf::from(location.trim_matches('"')).join("Cursor.exe");
                    if exe.is_absolute() && exe.is_file() {
                        return Some(exe);
                    }
                }
            }
        }
    }
    None
}

pub fn resolve_cursor_path(manual: &str) -> Option<PathBuf> {
    let manual = manual.trim().trim_matches('"');
    if manual.is_empty() {
        return detect_cursor_path();
    }
    let path = PathBuf::from(manual);
    #[cfg(windows)]
    let path = if path.is_dir() {
        path.join("Cursor.exe")
    } else {
        path
    };
    #[cfg(windows)]
    if !path.file_name()?.eq_ignore_ascii_case("Cursor.exe") {
        return None;
    }
    (path.is_absolute() && path.is_file()).then_some(path)
}

/// Detects the installed Cursor executable path on the current OS.
pub fn detect_cursor_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = std::env::var_os("PATH").and_then(|p| from_search_path(&p)) {
            return Some(exe);
        }
        let mut candidates = Vec::new();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("cursor")
                    .join("Cursor.exe"),
            );
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            candidates.push(PathBuf::from(&pf).join("cursor").join("Cursor.exe"));
        }
        candidates
            .into_iter()
            .find(|p| p.is_file())
            .or_else(from_registry)
    }
    #[cfg(target_os = "macos")]
    {
        let p = PathBuf::from("/Applications/Cursor.app/Contents/MacOS/Cursor");
        p.is_file().then_some(p)
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        ["/usr/bin/cursor", "/usr/local/bin/cursor"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    }
}

pub fn has_grok_build_engine(exe: &Path) -> bool {
    let Some(root) = exe.parent() else {
        return false;
    };
    let resources = if root.ends_with("MacOS") {
        root.join("../Resources")
    } else {
        root.join("resources")
    };
    resources
        .join("app/molten/dist/engine/engine.cjs")
        .is_file()
}

/// Returns whether a Grok Build desktop profile exists on this machine.
pub fn has_grok_build_profile() -> bool {
    std::env::home_dir().is_some_and(|home| home.join(".grok").join("build-desktop").is_dir())
}

/// Returns whether Cursor appears to be currently running.
pub fn is_cursor_running(manual: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        resolve_cursor_path(manual)
            .is_some_and(|path| cursor_grok_windows::has_editor_window(&path))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = manual;
        Command::new("pgrep")
            .args(["-x", "Cursor"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchResult {
    pub pid: u32,
    pub was_running: bool,
    pub killed: bool,
    pub relaunched: bool,
    pub cursor_path: PathBuf,
    pub details: Vec<String>,
}

/// 只给本次启动的子进程传递本地连接，保留已有编辑器的代理、TLS 和登录设置。
pub fn launch_command(
    path: &Path,
    workspace: &str,
    proxy: Option<(std::net::SocketAddr, &Path)>,
) -> Result<Command, String> {
    let mut cmd = Command::new(path);
    if !workspace.trim().is_empty() {
        let dir = Path::new(workspace.trim());
        if !dir.is_absolute() || !dir.is_dir() {
            return Err("工作目录不存在或不是绝对路径".into());
        }
        cmd.arg(dir);
    }
    if let Some((addr, ca)) = proxy {
        if !addr.ip().is_loopback() || addr.port() == 0 || !ca.is_file() {
            return Err("启动客户端需要可用的本地代理端口和证书".into());
        }
        let url = format!("http://{addr}");
        let mut bypass = String::from("localhost,127.0.0.1,::1");
        if let Some(existing) = std::env::var_os("NO_PROXY").filter(|s| !s.is_empty()) {
            bypass.push(',');
            bypass.push_str(&existing.to_string_lossy());
        }
        cmd.env("HTTP_PROXY", &url)
            .env("HTTPS_PROXY", &url)
            .env("NO_PROXY", bypass)
            .env("NODE_EXTRA_CA_CERTS", ca)
            .env("NODE_USE_ENV_PROXY", "1");
    }
    Ok(cmd)
}

#[cfg(not(windows))]
fn close_editor(_path: &Path) -> Result<bool, String> {
    if is_cursor_running("") {
        return Err("请先保存工作并正常退出客户端，再从助手启动。".into());
    }
    Ok(false)
}

pub fn launch_path(manual: &str) -> Result<PathBuf, String> {
    resolve_cursor_path(manual).ok_or_else(|| {
        if manual.trim().is_empty() {
            "未检测到 Cursor 安装路径，请在设置中选择客户端".into()
        } else {
            "指定的 Cursor 路径无效，请检查安装位置".into()
        }
    })
}

/// 等用户保存和关闭客户端时不持有助手生命周期锁，真正创建进程前再检查退出状态。
pub struct PreparedLaunch {
    command: Command,
    path: PathBuf,
    was_running: bool,
}

impl PreparedLaunch {
    pub fn prepare(
        path: PathBuf,
        workspace: &str,
        proxy: Option<(std::net::SocketAddr, &Path)>,
        restart: bool,
    ) -> Result<Self, String> {
        let command = launch_command(&path, workspace, proxy)?;
        let was_running = restart && close_editor(&path)?;
        Ok(Self {
            command,
            path,
            was_running,
        })
    }

    pub fn spawn(mut self) -> Result<LaunchResult, String> {
        let mut child = self
            .command
            .spawn()
            .map_err(|e| format!("启动客户端失败：{e}"))?;
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(LaunchResult {
            pid,
            was_running: self.was_running,
            killed: false,
            relaunched: true,
            cursor_path: self.path,
            details: vec![],
        })
    }
}
/// Returns a deterministic, anonymized device ID derived from machine hostname + username.
pub fn get_device_id() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(format!("cursor-byok:{host}:{user}").as_bytes());
    hex::encode(hasher.finalize())[..32].to_string()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn discovers_both_launchers_without_executing_them() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("非默认路径/应用/resources/app/bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = root.path().join("非默认路径/应用/Cursor.exe");
        fs::write(&exe, []).unwrap();
        assert_eq!(
            resolve_cursor_path(exe.parent().unwrap().to_str().unwrap()),
            Some(exe.clone())
        );
        assert!(resolve_cursor_path("Cursor.exe").is_none());
        let app = bin.parent().unwrap();
        fs::write(app.join("product.json"), r#"{"version":"3.36.4"}"#).unwrap();
        fs::write(app.join("package.json"), r#"{"version":"3.36.3"}"#).unwrap();
        assert_eq!(
            crate::cursorcapabilities::scan_path(exe.to_str().unwrap()).version,
            "3.36.4"
        );
        fs::write(app.join("product.json"), r#"{"version":"invalid"}"#).unwrap();
        assert_eq!(
            crate::cursorcapabilities::scan_path(exe.to_str().unwrap()).version,
            "3.36.3"
        );
        for name in ["grok-build.cmd", "cursor.cmd"] {
            let launcher = bin.join(name);
            fs::write(&launcher, "exit 9").unwrap();
            assert_eq!(
                from_search_path(bin.as_os_str()).as_deref(),
                Some(exe.as_path())
            );
            fs::remove_file(launcher).unwrap();
        }
        assert_eq!(from_search_path(bin.as_os_str()), None);
    }
}
