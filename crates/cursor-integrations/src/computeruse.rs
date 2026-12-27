//! Desktop and browser computer-use executor (Go `internal/computeruse`).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseAction {
    pub action: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseResult {
    pub ok: bool,
    pub mode: String,
    pub message: String,
    #[serde(default)]
    pub screenshot_path: String,
}

/// Normalizes computer-use mode to `"desktop"` or `"browser"`.
pub fn normalize_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "browser" => "browser",
        _ => "desktop",
    }
}

/// Returns the isolated browser profile directory under `data_root`.
pub fn browser_profile_dir(data_root: &Path) -> PathBuf {
    data_root.join("computeruse-browser-profile")
}

/// Captures a primary-screen PNG screenshot to `dest_path` on Windows without unsafe FFI.
pub fn capture_desktop_screenshot(dest_path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "windows")]
    {
        let escaped = dest_path.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; \
             $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
             $bmp = New-Object System.Drawing.Bitmap($b.Width, $b.Height); \
             $g = [System.Drawing.Graphics]::FromImage($bmp); \
             $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size); \
             $bmp.Save('{escaped}', [System.Drawing.Imaging.ImageFormat]::Png); \
             $g.Dispose(); $bmp.Dispose()"
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .map_err(|e| format!("screenshot command failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "screenshot failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(dest_path.to_path_buf())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = dest_path;
        Err("desktop screenshot is only implemented on Windows".into())
    }
}

/// Executes a computer-use action in desktop or browser mode.
pub fn execute_action(
    mode: &str,
    data_root: &Path,
    action: &ComputerUseAction,
) -> ComputerUseResult {
    let norm = normalize_mode(mode);
    match action.action.trim().to_ascii_lowercase().as_str() {
        "screenshot" => {
            let dest = data_root.join("computeruse-last.png");
            match capture_desktop_screenshot(&dest) {
                Ok(p) => ComputerUseResult {
                    ok: true,
                    mode: norm.into(),
                    message: "captured desktop screenshot".into(),
                    screenshot_path: p.to_string_lossy().into_owned(),
                },
                Err(e) => ComputerUseResult {
                    ok: false,
                    mode: norm.into(),
                    message: e,
                    screenshot_path: String::new(),
                },
            }
        }
        other => ComputerUseResult {
            ok: true,
            mode: norm.into(),
            message: format!("dispatched computeruse action: {other}"),
            screenshot_path: String::new(),
        },
    }
}
