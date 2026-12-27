//! A fallback for the project's agent notes (Go `agentsmd.go`): when the
//! client's rules may be incomplete, `AGENTS.md`, `CLAUDE.md` and `GEMINI.md`
//! in the workspace root are added as rules that belong to no file.

use std::collections::HashSet;

use cursor_proto::agent::v1::{CursorRule, RequestContext, RequestContextEnv};

use crate::go_path;
use crate::prompt_guard::guard_cursor_rules;

const CANDIDATES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "GEMINI.md"];

fn root_from_env(env: Option<&RequestContextEnv>) -> String {
    let Some(env) = env else {
        return String::new();
    };
    let folder = env.project_folder.trim();
    if !folder.is_empty() {
        return folder.to_string();
    }
    env.workspace_paths
        .iter()
        .map(|path| path.trim())
        .find(|path| !path.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// The workspace root a request names: its environment first, then the MCP
/// file-system options, then the environment's own fallbacks.
pub fn workspace_root(context: &RequestContext) -> String {
    let from_env = root_from_env(context.env.as_ref());
    if !from_env.is_empty() {
        return from_env;
    }
    let dir = context
        .mcp_file_system_options
        .as_ref()
        .map(|options| options.workspace_project_dir.trim())
        .unwrap_or_default();
    if !dir.is_empty() {
        return dir.to_string();
    }
    root_from_env(context.env.as_ref())
}

/// Adds the notes files the client did not send; how many were added. A
/// client that says its rules are complete is left alone.
pub fn add_agents_files(context: &mut RequestContext) -> usize {
    if context.rules_info_complete.unwrap_or(false) {
        return 0;
    }
    let root = workspace_root(context).trim().to_string();
    if root.is_empty() {
        return 0;
    }
    let mut seen: HashSet<String> = context
        .rules
        .iter()
        .map(|rule| rule.full_path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect();
    let mut added = 0;
    for name in CANDIDATES {
        let full_path = go_path::join(&[&root, name]);
        if seen.contains(&full_path) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&full_path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        if text.is_empty() {
            continue;
        }
        seen.insert(full_path.clone());
        context.non_file_rules.push(CursorRule {
            full_path,
            content: text,
            ..Default::default()
        });
        added += 1;
    }
    if added > 0 {
        context.non_file_rules = guard_cursor_rules(&context.non_file_rules);
    }
    added
}
