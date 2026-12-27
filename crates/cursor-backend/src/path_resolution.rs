//! Finding the file a tool call means when the model gives a path the
//! workspace does not literally have (Go `path_resolution.go`).

use std::collections::HashSet;
use std::path::Path;

use crate::go_path;

const SEP: char = if cfg!(windows) { '\\' } else { '/' };

/// The workspace folders, cleaned and without repeats; the project folder
/// comes last.
pub fn compact_workspace_paths(workspace_paths: &[String], project_folder: &str) -> Vec<String> {
    let mut items: Vec<&str> = workspace_paths.iter().map(String::as_str).collect();
    let project = project_folder.trim();
    if !project.is_empty() {
        items.push(project);
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cleaned = go_path::clean(trimmed);
        if seen.insert(cleaned.clone()) {
            result.push(cleaned);
        }
    }
    result
}

/// Whether a path from a tool call is absolute on any platform: rooted,
/// a UNC share, or a drive letter with a separator.
pub fn is_absolute_tool_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('/') || trimmed.starts_with("\\\\") {
        return true;
    }
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn to_slash(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// Every spelling a path may have been recorded under in the request's file
/// contents: as given, cleaned, with slashes, and relative to each root.
pub fn build_path_aliases(
    original_path: &str,
    resolved_path: &str,
    workspace_roots: &[String],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut aliases = Vec::new();
    let mut add = |value: &str| {
        let trimmed = value.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            aliases.push(trimmed.to_string());
        }
    };
    for candidate in [original_path, resolved_path] {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        add(trimmed);
        add(&go_path::clean(trimmed));
        add(&to_slash(&go_path::clean(trimmed)));
    }
    for candidate in [original_path, resolved_path] {
        let cleaned = go_path::clean(candidate.trim());
        if cleaned.is_empty() {
            continue;
        }
        for root in workspace_roots {
            if let Ok(rel) = go_path::rel(root, &cleaned)
                && rel != "."
                && !rel.starts_with(&format!("..{SEP}"))
                && rel != ".."
            {
                add(&rel);
                add(&to_slash(&rel));
            }
        }
    }
    aliases
}

/// The contents the request carried for a file, under any spelling of it.
pub fn lookup_request_file_contents<'a>(
    contents: &'a std::collections::HashMap<String, String>,
    workspace_roots: &[String],
    original_path: &str,
    resolved_path: &str,
) -> Option<&'a String> {
    if contents.is_empty() {
        return None;
    }
    build_path_aliases(original_path, resolved_path, workspace_roots)
        .iter()
        .find_map(|alias| contents.get(alias))
}

/// The path's elements after its volume and root.
pub fn split_path_parts(path: &str) -> Vec<String> {
    let cleaned = go_path::clean(path.trim());
    if cleaned.is_empty() {
        return Vec::new();
    }
    let volume = go_path::volume_name(&cleaned);
    let rest = &cleaned[volume.len()..];
    let rest = rest.strip_prefix(SEP).unwrap_or(rest);
    if rest.is_empty() {
        return Vec::new();
    }
    rest.split(SEP)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// Go's `strings.EqualFold`.
fn equal_fold(a: &str, b: &str) -> bool {
    crate::mcp_runtime::equal_fold(a, b)
}

fn last_index_fold(items: &[String], target: &str) -> Option<usize> {
    items
        .iter()
        .rposition(|item| equal_fold(item.trim(), target.trim()))
}

fn join_root_with_suffix(workspace_root: &str, suffix_parts: &[String]) -> String {
    let root = go_path::clean(workspace_root.trim());
    if root.is_empty() {
        return String::new();
    }
    let mut parts = suffix_parts;
    if let Some(first) = parts.first()
        && equal_fold(first, &go_path::base(&root))
    {
        parts = &parts[1..];
    }
    if parts.is_empty() {
        return root;
    }
    let mut all = vec![root.as_str()];
    all.extend(parts.iter().map(String::as_str));
    go_path::join(&all)
}

/// Whether a candidate can be used: it exists (and is a file, unless a
/// folder is wanted), or, when it need not exist, its folder does.
fn candidate_usable(path: &str, require_existing: bool) -> bool {
    let cleaned = go_path::clean(path.trim());
    if cleaned.is_empty() {
        return false;
    }
    if let Ok(info) = std::fs::metadata(&cleaned) {
        return !info.is_dir() || require_existing;
    }
    if require_existing {
        return false;
    }
    let parent = go_path::dir(&cleaned);
    if parent.is_empty() || parent == "." || parent == cleaned {
        return false;
    }
    Path::new(&parent).is_dir()
}

/// The real path for one the model wrote: itself if it is usable, else
/// under a workspace root, else matched by the root's name or by its
/// longest tail that exists under a root.
pub fn resolve_workspace_path(
    path: &str,
    workspace_roots: &[String],
    require_existing: bool,
) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = go_path::clean(trimmed);
    if candidate_usable(&cleaned, require_existing) {
        return Some(cleaned);
    }
    if workspace_roots.is_empty() {
        return None;
    }
    if !go_path::is_abs(&cleaned) {
        return workspace_roots.iter().find_map(|root| {
            let candidate = go_path::join(&[root, &cleaned]);
            candidate_usable(&candidate, require_existing).then(|| go_path::clean(&candidate))
        });
    }
    let parts = split_path_parts(&cleaned);
    if parts.is_empty() {
        return None;
    }
    for root in workspace_roots {
        let base = go_path::base(root);
        let base = base.trim();
        if base.is_empty() || base == "." || base == SEP.to_string() {
            continue;
        }
        if let Some(index) = last_index_fold(&parts, base) {
            let candidate = if index + 1 < parts.len() {
                let mut all = vec![root.as_str()];
                all.extend(parts[index + 1..].iter().map(String::as_str));
                go_path::join(&all)
            } else {
                root.clone()
            };
            if candidate_usable(&candidate, require_existing) {
                return Some(go_path::clean(&candidate));
            }
        }
    }
    for suffix_len in (1..=parts.len()).rev() {
        let suffix = &parts[parts.len() - suffix_len..];
        for root in workspace_roots {
            let candidate = join_root_with_suffix(root, suffix);
            if candidate_usable(&candidate, require_existing) {
                return Some(go_path::clean(&candidate));
            }
        }
    }
    None
}
