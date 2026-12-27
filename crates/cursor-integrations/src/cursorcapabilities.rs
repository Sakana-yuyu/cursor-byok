//! Installed Cursor capability & version scanner (Go `internal/cursorcapabilities`).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cursor;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCapabilities {
    pub detected: bool,
    pub executable_path: String,
    pub version: String,
    pub supports_agent_v1: bool,
    pub supports_bidi_append: bool,
    pub supports_grok_build: bool,
}

/// Scans the installed Cursor bundle (if present) for version and supported capabilities.
pub fn scan() -> CursorCapabilities {
    scan_path("")
}

pub fn scan_path(manual: &str) -> CursorCapabilities {
    let Some(exe) = cursor::resolve_cursor_path(manual) else {
        return CursorCapabilities {
            supports_grok_build: cursor::has_grok_build_profile(),
            ..Default::default()
        };
    };
    let version = read_bundle_version(&exe).unwrap_or_default();
    CursorCapabilities {
        detected: true,
        executable_path: exe.to_string_lossy().into_owned(),
        version,
        supports_agent_v1: true,
        supports_bidi_append: true,
        supports_grok_build: cursor::has_grok_build_engine(&exe),
    }
}

fn read_bundle_version(exe: &Path) -> Option<String> {
    let root = exe.parent()?;
    let candidates = [
        root.join("resources/app/product.json"),
        root.join("../Resources/app/product.json"),
        root.join("resources").join("app").join("package.json"),
        root.join("..")
            .join("Resources")
            .join("app")
            .join("package.json"),
    ];
    for path in candidates {
        if fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 4 << 20)
            && let Ok(bytes) = fs::read(&path)
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
            && let Some(v) = val.get("version").and_then(Value::as_str)
            && semver::Version::parse(v).is_ok()
        {
            return Some(v.to_string());
        }
    }
    None
}
