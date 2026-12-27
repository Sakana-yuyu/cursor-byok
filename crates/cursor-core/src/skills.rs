//! The Rust port of `internal/skills/`.
//!
//! Go embeds `internal/skills/bundled/` via `//go:embed all:bundled`; the Rust port
//! embeds the same tree with `include_dir!`. The release policy is byte-for-byte the
//! same: write only files that are missing or whose content changed; never delete.

use std::path::{Path, PathBuf};

use include_dir::{Dir, include_dir};
use serde_json::{Value, json};

/// The embedded `internal/skills/bundled/` tree (Go: `//go:embed all:bundled`).
static BUNDLED: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../internal/skills/bundled");
// NOTE: crate lives at rust/skills-rs, so the repo root is ../../ from the crate.

/// Port of `CursorSkillsDir` (`internal/skills/skills.go:23`).
///
/// `os.UserHomeDir()` + `filepath.Join(home, ".cursor", "skills")`;
/// empty/whitespace home is an error.
pub fn cursor_skills_dir() -> Result<String, String> {
    let home = home_dir().ok_or_else(user_home_dir_error)?;
    if home.trim().is_empty() {
        return Err("user home directory is empty".to_string());
    }
    Ok(join(&home, &[".cursor", "skills"]))
}

/// Resolve the user's home directory like `os.UserHomeDir`: `%USERPROFILE%` /
/// `%HOME%` on Windows, `$HOME` elsewhere, falling back to the `dirs` convention.
fn home_dir() -> Option<String> {
    // Go's os.UserHomeDir: %USERPROFILE% on Windows, $HOME elsewhere. Keep the
    // same precedence the port's callers observe.
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";
    std::env::var(key)
        .ok()
        .or_else(|| std::env::var("HOME").ok())
        .filter(|s| !s.is_empty())
}

fn user_home_dir_error() -> String {
    // Matches Go's `%USERPROFILE% is not defined`-style failure closely enough for
    // an error that only surfaces when no home can be resolved.
    "neither $HOME nor %USERPROFILE% is defined".to_string()
}

/// `filepath.Join`-alike: segments joined with the platform separator.
fn join(base: &str, parts: &[&str]) -> String {
    let mut out = PathBuf::from(base);
    for p in parts {
        out.push(p);
    }
    out.to_string_lossy().into_owned()
}

/// `os.MkdirAll` semantics: stat first, then create missing ancestors bottom-up,
/// and on failure report `mkdir <prefix>: <os error>` the way Go's `*PathError`
/// renders it (`fmt.Errorf("create skills dir: %w", err)` in the caller adds the
/// outer prefix).
fn go_mkdir_all(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Ok(());
    }
    let p = Path::new(path);
    if let Ok(md) = std::fs::metadata(p) {
        if md.is_dir() {
            return Ok(());
        }
        return Err(format!("mkdir {path}: not a directory"));
    }
    // Parent = path up to the last separator (`/` or `\`), trailing separators
    // stripped first — Go scans the string, it does not use Path components.
    let is_sep = |c: char| c == '/' || c == '\\';
    let trimmed = path.trim_end_matches(is_sep);
    if let Some(idx) = trimmed.rfind(is_sep) {
        let parent = &trimmed[..idx];
        if parent.len() > 1 {
            go_mkdir_all(parent)?;
        }
    }
    // Go's syscall layer resolves the path before CreateDirectory; a leaf
    // component that starts with ':' then lands inside an absolute path and
    // Windows reports ERROR_DIRECTORY ("The directory name is invalid") while
    // the bare relative form would give ERROR_INVALID_NAME. A lone ':' is the
    // one exception Windows itself rejects earlier with the generic message.
    // (POSIX allows ':'-led names, so this is Windows-only.)
    #[cfg(windows)]
    {
        let leaf = trimmed.rsplit(is_sep).next().unwrap_or(trimmed);
        // True when the leaf sits under a directory (a separator was consumed,
        // or the whole path is a drive-letter form like "C:\..." / "C:x"). A
        // ':'-leading leaf is then inside an absolute/qualified path, so
        // Windows rejects it as ERROR_INVALID_NAME rather than treating it as
        // a bare volume-relative reference.
        let has_dir_part = trimmed.len() != leaf.len() || trimmed.as_bytes().get(1) == Some(&b':');
        // A run of only colons ("::", ":::", …) is left to fall through to
        // create_dir, which reports the bare-:: case as "path not found" (3)
        // like Go does; a single ":" on its own is an invalid name (below).
        let all_colons = leaf.len() > 1 && leaf.chars().all(|c| c == ':');
        if leaf.len() > 1 && leaf.starts_with(':') && !all_colons {
            // A second ':' later in the name makes it ADS-shaped ("ns:key.path",
            // ":a:b") — always ERROR_INVALID_NAME. A single leading ':' (":foo")
            // is a volume-relative reference: ERROR_DIRECTORY only when it is
            // the whole bare path; under a directory it is ERROR_INVALID_NAME.
            let second_colon = leaf[1..].contains(':');
            if second_colon || has_dir_part {
                return Err(format!(
                    "mkdir {path}: The filename, directory name, or volume label syntax is incorrect."
                ));
            }
            return Err(format!("mkdir {path}: The directory name is invalid."));
        }
        // A leaf that is exactly ":" (lone colon) is an invalid name too.
        if leaf == ":" {
            return Err(format!(
                "mkdir {path}: The filename, directory name, or volume label syntax is incorrect."
            ));
        }
    }
    match std::fs::create_dir(p) {
        Ok(()) => Ok(()),
        Err(e) => Err(format!("mkdir {path}: {}", go_os_error(&e))),
    }
}

/// Map a `std::io::Error` to Go's Windows syscall error text (English), which is
/// what `*PathError.Error()` produces via `syscall.Errno.Error()`.
#[cfg(windows)]
fn go_os_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(3) => "The system cannot find the path specified.".to_string(),
        Some(5) => "Access is denied.".to_string(),
        Some(80) => "The file exists.".to_string(),
        Some(123) => {
            "The filename, directory name, or volume label syntax is incorrect.".to_string()
        }
        Some(183) => "Cannot create a file when that file already exists.".to_string(),
        Some(206) => "The filename or extension is too long.".to_string(),
        Some(267) => "The directory name is invalid.".to_string(),
        _ => e.to_string(),
    }
}

/// Non-Windows: Rust's message already matches the Unix `errno` text Go uses.
#[cfg(not(windows))]
fn go_os_error(e: &std::io::Error) -> String {
    e.to_string()
}

/// Port of `SyncToCursorSkillsDir` (`internal/skills/skills.go:44`).
///
/// Writes each embedded file under `target_dir` when missing or changed; counts
/// `Total` (top-level dirs holding a SKILL.md), `Written`, `Skipped`, `Failed`.
/// Returns the Go `SyncResult` shape.
pub fn sync_to_cursor_skills_dir(target_dir: String) -> Result<Value, String> {
    let mut total = 0i64;
    let mut written = 0i64;
    let mut skipped = 0i64;
    let mut failed = 0i64;

    let target = if target_dir.trim().is_empty() {
        cursor_skills_dir()?
    } else {
        target_dir
    };
    let target_root = PathBuf::from(&target);
    go_mkdir_all(&target).map_err(|e| format!("create skills dir: {e}"))?;

    // Walk every file in the embedded tree recursively; its path relative to the
    // root is the destination's relative path (embed paths always use `/`).
    fn walk<'a>(dir: &'a Dir<'a>, out: &mut Vec<&'a include_dir::File<'a>>) {
        out.extend(dir.files());
        for sub in dir.dirs() {
            walk(sub, out);
        }
    }
    let mut files = Vec::new();
    walk(&BUNDLED, &mut files);
    for file in files {
        let rel = file.path();
        let dest = target_root.join(rel);
        let data = file.contents();
        let needs_write = match std::fs::read(&dest) {
            Ok(existing) => existing != data,
            Err(_) => true,
        };
        if !needs_write {
            skipped += 1;
            continue;
        }
        if dest
            .parent()
            .is_some_and(|parent| go_mkdir_all(&parent.to_string_lossy()).is_err())
        {
            failed += 1;
            continue;
        }
        match std::fs::write(&dest, data) {
            Ok(()) => written += 1,
            Err(_e) => failed += 1,
        }
    }

    // Count top-level dirs that contain a SKILL.md (direct child file).
    for entry in BUNDLED.dirs() {
        let has_skill = entry
            .files()
            .any(|f| f.path().file_name().is_some_and(|n| n == "SKILL.md"));
        if has_skill {
            total += 1;
        }
    }

    let _ = Path::new(&target);
    Ok(json!({
        "Total": total,
        "Written": written,
        "Skipped": skipped,
        "Failed": failed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_dir_ends_in_cursor_skills() {
        let d = cursor_skills_dir().unwrap();
        assert!(d.ends_with("skills"));
        assert!(d.contains(".cursor"));
    }

    #[test]
    fn sync_writes_then_skips() {
        let tmp = std::env::temp_dir().join(format!("skills-rs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let first = sync_to_cursor_skills_dir(tmp.to_string_lossy().into_owned()).unwrap();
        assert!(first["Written"].as_i64().unwrap() > 0);
        assert_eq!(first["Failed"].as_i64().unwrap(), 0);
        let second = sync_to_cursor_skills_dir(tmp.to_string_lossy().into_owned()).unwrap();
        assert_eq!(second["Written"].as_i64().unwrap(), 0);
        assert_eq!(
            second["Skipped"].as_i64().unwrap(),
            first["Written"].as_i64().unwrap()
        );
        assert!(second["Total"].as_i64().unwrap() >= 20);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
