//! Skills from the folders of the common coding tools, put together in a
//! fixed order and by name (Go `skill_multisource.go` and the scan in
//! `skill_store.go`). The folder list takes the home folder as an argument.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::skill_store::{
    GlobalSkill, go_lower, has_enabled_setting, read_skill_file, scan_legacy_root, source_enabled,
};

pub const CURSOR: &str = "cursor";
pub const CURSOR_BUILTIN: &str = "cursor-builtin";
pub const TRAE: &str = "trae";
pub const WINDSURF: &str = "windsurf";
pub const CLAUDE: &str = "claude";
pub const CODEX: &str = "codex";
pub const GEMINI: &str = "gemini";
pub const COPILOT: &str = "copilot";
pub const CLINE: &str = "cline";
pub const SHARED: &str = "shared";
pub const ZCODE: &str = "zcode";
pub const ZCODE_PLUGIN: &str = "zcode-plugin";
pub const BYOK: &str = "byok";

/// A skill and the tool whose folder it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcedSkill {
    pub skill: GlobalSkill,
    pub source: &'static str,
}

/// A folder to scan and whose skills they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanRoot {
    pub path: PathBuf,
    pub source: &'static str,
}

/// The plug-in skill folders `~/.zcode/cli/plugins/cache/*/*/skills`.
fn zcode_plugin_dirs(home: &Path) -> Vec<PathBuf> {
    let cache = home
        .join(".zcode")
        .join("cli")
        .join("plugins")
        .join("cache");
    let mut dirs = Vec::new();
    for marketplace in sorted_entries(&cache) {
        if !marketplace.is_dir() {
            continue;
        }
        for plugin in sorted_entries(&marketplace) {
            if !plugin.is_dir() {
                continue;
            }
            let skills = plugin.join("skills");
            if skills.is_dir() {
                dirs.push(skills);
            }
        }
    }
    dirs
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    paths
}

/// The folders to scan, most important first: those of the workspace, then
/// the user's, each in the order Cursor, Trae, Windsurf, Claude, Codex,
/// Gemini, Copilot, Cline, shared, ZCode, ZCode plug-ins, the old BYOK.
pub fn ordered_scan_roots(home: Option<&Path>, workspace_root: &str) -> Vec<ScanRoot> {
    let ws = workspace_root.trim();
    let home = home.filter(|h| !h.as_os_str().to_string_lossy().trim().is_empty());
    let mut workspace_roots = Vec::new();
    let mut roots = Vec::new();
    let mut workspace = |parts: &[&str], source| {
        if !ws.is_empty() {
            let mut path = PathBuf::from(ws);
            path.extend(parts);
            workspace_roots.push(ScanRoot { path, source });
        }
    };
    workspace(&[".cursor", "skills"], CURSOR);
    workspace(&[".trae", "skills"], TRAE);
    workspace(&[".windsurf", "skills"], WINDSURF);
    workspace(&[".claude", "skills"], CLAUDE);
    workspace(&[".gemini", "skills"], GEMINI);
    workspace(&[".cline", "skills"], CLINE);
    workspace(&[".agents", "skills"], SHARED);
    workspace(&[".zcode", "skills"], ZCODE);
    if let Some(home) = home {
        let user = |parts: &[&str], source| {
            let mut path = home.to_owned();
            path.extend(parts);
            ScanRoot { path, source }
        };
        roots.push(user(&[".cursor", "skills"], CURSOR));
        roots.push(user(&[".cursor", "skills-cursor"], CURSOR_BUILTIN));
        roots.push(user(&[".trae", "skills"], TRAE));
        roots.push(user(&[".codeium", "windsurf", "skills"], WINDSURF));
        roots.push(user(&[".claude", "skills"], CLAUDE));
        roots.push(user(&[".codex", "skills"], CODEX));
        roots.push(user(&[".codex", "skills", ".system"], CODEX));
        roots.push(user(&[".gemini", "skills"], GEMINI));
        roots.push(user(&[".copilot", "skills"], COPILOT));
        roots.push(user(&[".cline", "skills"], CLINE));
        roots.push(user(&[".agents", "skills"], SHARED));
        roots.push(user(&[".zcode", "skills"], ZCODE));
        for path in zcode_plugin_dirs(home) {
            roots.push(ScanRoot {
                path,
                source: ZCODE_PLUGIN,
            });
        }
        roots.push(user(&[".cursor-local-assistant-v2", "skills"], BYOK));
    }
    workspace_roots.extend(roots);
    workspace_roots
}

/// Scans one skills folder: valid skills, and those with something wrong.
pub fn scan_root_with_diagnostics(
    root: &Path,
    source: &'static str,
) -> (Vec<SourcedSkill>, Vec<SourcedSkill>) {
    let mut skills = Vec::new();
    let mut diagnostics = Vec::new();
    if root.as_os_str().to_string_lossy().trim().is_empty() {
        return (skills, diagnostics);
    }
    for entry in sorted_entries(root) {
        let name = entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if source == CODEX && name == ".system" {
            continue;
        }
        // A link to a folder counts as a folder.
        if !std::fs::metadata(&entry)
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let (mut skill, valid) = read_skill_file(&entry.join("SKILL.md"));
        if !valid {
            if !skill.diagnostics.is_empty() {
                if skill.name.trim().is_empty() {
                    skill.name = name;
                }
                diagnostics.push(SourcedSkill { skill, source });
            }
            continue;
        }
        skills.push(SourcedSkill { skill, source });
    }
    (skills, diagnostics)
}

/// All skills of the tools' folders, a name once (the first folder wins),
/// ordered by name; plus the invalid ones.
pub fn scan_all(
    home: Option<&Path>,
    workspace_root: &str,
) -> (Vec<SourcedSkill>, Vec<SourcedSkill>) {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    let mut diagnostics = Vec::new();
    for root in ordered_scan_roots(home, workspace_root) {
        let (valid, invalid) = scan_root_with_diagnostics(&root.path, root.source);
        diagnostics.extend(invalid);
        for skill in valid {
            let key = go_lower(skill.skill.name.trim());
            if !key.is_empty() && seen.insert(key) {
                merged.push(skill);
            }
        }
    }
    merged.sort_by(|a, b| a.skill.name.cmp(&b.skill.name));
    (merged, diagnostics)
}

/// What the settings allow to be scanned.
#[derive(Clone, Debug, Default)]
pub struct ScanSettings {
    pub enabled: bool,
    pub sources: Option<HashMap<String, bool>>,
    pub enabled_skills: Option<HashMap<String, bool>>,
}

/// Keeps the skills whose source is on and which are switched on by name.
pub fn filter_scanned(skills: Vec<SourcedSkill>, settings: &ScanSettings) -> Vec<SourcedSkill> {
    skills
        .into_iter()
        .filter(|skill| {
            source_enabled(settings.sources.as_ref(), skill.source)
                && settings.enabled_skills.as_ref().is_some_and(|m| {
                    m.get(&go_lower(skill.skill.name.trim()))
                        .copied()
                        .unwrap_or(false)
                })
        })
        .collect()
}

/// The candidates for activation: the tools' folders plus the old BYOK
/// folder `root`, a name once, ordered by name.
pub fn scan_for_workspace(
    home: Option<&Path>,
    workspace_root: &str,
    root: &str,
    settings: &ScanSettings,
) -> Vec<GlobalSkill> {
    if !settings.enabled || !has_enabled_setting(settings.enabled_skills.as_ref()) {
        return Vec::new();
    }
    let merged = filter_scanned(scan_all(home, workspace_root).0, settings);
    let mut seen = HashSet::new();
    let mut skills = Vec::new();
    for skill in merged {
        let key = go_lower(skill.skill.name.trim());
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        skills.push(skill.skill);
    }
    if !root.trim().is_empty()
        && source_enabled(settings.sources.as_ref(), BYOK)
        && let Ok(legacy) = scan_legacy_root(Path::new(root))
    {
        {
            for skill in legacy {
                let key = go_lower(skill.name.trim());
                if key.is_empty() {
                    continue;
                }
                let on = settings
                    .enabled_skills
                    .as_ref()
                    .is_some_and(|m| m.get(&key).copied().unwrap_or(false));
                if !on || !seen.insert(key) {
                    continue;
                }
                skills.push(skill);
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

// ------------------------------------------------------------- scan cache

use std::sync::Mutex;

/// Go `skillScanFingerprint`: every root as `source|path` with the folder's
/// own stamp, then every `<root>/<entry>/SKILL.md` with its stamp, so an
/// in-place edit invalidates the cache. Missing folders stamp as `missing`;
/// the operating system closes the key because paths are compared as text.
pub fn scan_fingerprint(roots: &[ScanRoot]) -> String {
    let stamp = |path: &Path| -> String {
        match std::fs::metadata(path) {
            Ok(info) => {
                let nanos = info
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0);
                format!("{nanos}:{}", info.len())
            }
            Err(_) => "missing".into(),
        }
    };
    let mut out = String::new();
    for root in roots {
        out.push_str(root.source);
        out.push('|');
        out.push_str(&root.path.to_string_lossy());
        out.push_str(&stamp(&root.path));
        out.push('\n');
        if let Ok(entries) = std::fs::read_dir(&root.path) {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            // os.ReadDir answers sorted by filename.
            names.sort();
            for name in names {
                let skill_path = root.path.join(&name).join("SKILL.md");
                let Ok(info) = std::fs::metadata(&skill_path) else {
                    continue;
                };
                if info.is_dir() {
                    continue;
                }
                out.push_str(&skill_path.to_string_lossy());
                out.push('|');
                out.push_str(&stamp(&skill_path));
                out.push('\n');
            }
        }
    }
    out.push_str("os=");
    // Go's runtime.GOOS names the mac differently than Rust does.
    out.push_str(match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    });
    out
}

struct CacheSlot {
    fingerprint: String,
    skills: Vec<SourcedSkill>,
    diagnostics: Vec<SourcedSkill>,
}

static SCAN_CACHE: Mutex<Option<CacheSlot>> = Mutex::new(None);

/// `scanAllSkillRecords` with Go's single-slot cache: one fingerprinted scan
/// is kept so a request does not re-read every folder (the prefix cache
/// needs the injection stable). The cached vectors are cloned out.
pub fn scan_all_cached(
    home: Option<&Path>,
    workspace_root: &str,
) -> (Vec<SourcedSkill>, Vec<SourcedSkill>) {
    let roots = ordered_scan_roots(home, workspace_root);
    let fingerprint = scan_fingerprint(&roots);
    if let Some(slot) = SCAN_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        && slot.fingerprint == fingerprint
    {
        return (slot.skills.clone(), slot.diagnostics.clone());
    }
    let (skills, diagnostics) = scan_all(home, workspace_root);
    *SCAN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CacheSlot {
        fingerprint,
        skills: skills.clone(),
        diagnostics: diagnostics.clone(),
    });
    (skills, diagnostics)
}

/// `InvalidateSkillScanCache`: the management UI's rescan button.
pub fn invalidate_scan_cache() {
    *SCAN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
