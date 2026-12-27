//! Helpers for starting an MCP server over stdio: the tail of its error
//! output, and finding its command through the server's own environment.

use std::path::Path;

use crate::go_path;
use crate::skill_store::go_lower;

/// How much of a server's error output is kept to explain a failed start.
pub const STDERR_TAIL_LIMIT: usize = 16 * 1024;

/// The last bytes of a program's error output.
#[derive(Debug, Clone, Default)]
pub struct StderrBuffer {
    limit: usize,
    buf: Vec<u8>,
}

impl StderrBuffer {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            buf: Vec::new(),
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        if self.limit > 0 && self.buf.len() > self.limit {
            let start = self.buf.len() - self.limit;
            self.buf.drain(..start);
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.buf).trim().to_string()
    }

    /// ` (stderr: ...)` for an error message, or nothing.
    pub fn suffix(&self) -> String {
        let tail = self.text();
        if tail.is_empty() {
            String::new()
        } else {
            format!(" (stderr: {tail})")
        }
    }
}

fn separator() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

/// Go's `filepath.SplitList`.
pub fn split_list(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }
    if !cfg!(windows) {
        return path.split(':').map(str::to_string).collect();
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in path.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => out.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    out.push(current);
    out
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// Go's `strings.EqualFold`: equal under simple case folding, which only
/// maps one character to one.
pub(crate) fn equal_fold(left: &str, right: &str) -> bool {
    let mut a = left.chars();
    let mut b = right.chars();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                if x == y {
                    continue;
                }
                let lower = |c: char| single(c.to_lowercase()).unwrap_or(c);
                let upper = |c: char| single(c.to_uppercase()).unwrap_or(c);
                if lower(x) != lower(y) && upper(x) != upper(y) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

fn same_name(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        equal_fold(left, right)
    } else {
        left == right
    }
}

/// The value of the last entry for `key`.
pub fn env_lookup(env: &[String], key: &str) -> Option<String> {
    for entry in env.iter().rev() {
        if let Some((k, v)) = entry.split_once('=')
            && same_name(k, key)
        {
            return Some(v.to_string());
        }
    }
    None
}

/// The environment with `key` set; the first entry for it is replaced and
/// the others dropped.
pub fn set_env_value(env: &[String], key: &str, value: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(env.len() + 1);
    let mut replaced = false;
    for entry in env {
        if let Some((k, _)) = entry.split_once('=')
            && same_name(k, key)
        {
            if !replaced {
                out.push(format!("{key}={value}"));
                replaced = true;
            }
            continue;
        }
        out.push(entry.clone());
    }
    if !replaced {
        out.push(format!("{key}={value}"));
    }
    out
}

/// Two PATH lists as one, without repeats; the first comes first.
pub fn merge_path_lists(primary: &str, secondary: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for list in [primary, secondary] {
        for dir in split_list(list) {
            if dir.is_empty() || out.contains(&dir) {
                continue;
            }
            out.push(dir);
        }
    }
    out.join(&separator().to_string())
}

fn ext_of(command: &str) -> &str {
    for (i, c) in command.char_indices().rev() {
        if c == '/' || (cfg!(windows) && c == '\\') {
            break;
        }
        if c == '.' {
            return &command[i..];
        }
    }
    ""
}

/// The file names a command may have: on Windows the extensions of
/// `PATHEXT` are tried.
pub fn executable_names(command: &str, pathext: &str) -> Vec<String> {
    if !cfg!(windows) || !ext_of(command).is_empty() {
        return vec![command.to_string()];
    }
    let pathext = if pathext.trim().is_empty() {
        ".COM;.EXE;.BAT;.CMD"
    } else {
        pathext
    };
    let mut names = vec![command.to_string()];
    let mut seen = vec![go_lower(command)];
    for ext in pathext.split(';') {
        let ext = ext.trim();
        if ext.is_empty() {
            continue;
        }
        let ext = if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{ext}")
        };
        let name = format!("{command}{ext}");
        let key = go_lower(&name);
        if !seen.contains(&key) {
            seen.push(key);
            names.push(name);
        }
    }
    names
}

/// Looks for a command in the `PATH` of `env`; only absolute folders count.
pub fn look_path_in_env(command: &str, env: &[String]) -> Option<String> {
    let path = env_lookup(env, "PATH").unwrap_or_default();
    let pathext = env_lookup(env, "PATHEXT").unwrap_or_default();
    for dir in split_list(&path) {
        if dir.is_empty() || !go_path::is_abs(&dir) {
            continue;
        }
        for name in executable_names(command, &pathext) {
            let candidate = go_path::join(&[&dir, &name]);
            if Path::new(&candidate).is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// `windowsMCPFallbackPATH`: the folders Windows tools usually install to,
/// filtered to what exists. A GUI-launched process can miss the user-level
/// PATH entries an interactive shell would have.
pub fn windows_fallback_path(env: &[String]) -> String {
    if !cfg!(windows) {
        return String::new();
    }
    let program_files = env_lookup(env, "ProgramFiles").unwrap_or_default();
    let program_files_x86 = env_lookup(env, "ProgramFiles(x86)").unwrap_or_default();
    let mut local_app_data = env_lookup(env, "LOCALAPPDATA").unwrap_or_default();
    let mut app_data = env_lookup(env, "APPDATA").unwrap_or_default();
    let user_profile = env_lookup(env, "USERPROFILE").unwrap_or_default();
    let chocolatey = env_lookup(env, "ChocolateyInstall").unwrap_or_default();
    if local_app_data.is_empty() && !user_profile.is_empty() {
        local_app_data = go_path::join(&[&user_profile, "AppData", "Local"]);
    }
    if app_data.is_empty() && !user_profile.is_empty() {
        app_data = go_path::join(&[&user_profile, "AppData", "Roaming"]);
    }
    let candidates = [
        go_path::join(&[&program_files, "nodejs"]),
        go_path::join(&[&program_files_x86, "nodejs"]),
        go_path::join(&[&local_app_data, "Programs", "nodejs"]),
        go_path::join(&[&app_data, "npm"]),
        go_path::join(&[&local_app_data, "Microsoft", "WindowsApps"]),
        go_path::join(&[&local_app_data, "Programs", "Python"]),
        go_path::join(&[&program_files, "Python313"]),
        go_path::join(&[&program_files, "Python312"]),
        go_path::join(&[&program_files, "Python311"]),
        go_path::join(&[&user_profile, "scoop", "shims"]),
        go_path::join(&[&user_profile, ".bun", "bin"]),
        go_path::join(&[&user_profile, ".cargo", "bin"]),
        go_path::join(&[&chocolatey, "bin"]),
    ];
    let existing: Vec<String> = candidates
        .into_iter()
        .filter(|dir| !dir.is_empty() && Path::new(dir).is_dir())
        .collect();
    existing.join(&separator().to_string())
}

/// Go `resolveMCPStdioCommand`: a command with a path separator is used as
/// it is; otherwise the process PATH answers first, and on Windows the
/// fallback tool folders get one more try with the server's own env. The
/// error tells the operator what to do.
pub fn resolve_stdio_command(
    config: &crate::mcp_scanner::McpServerConfig,
) -> Result<String, String> {
    let command = config.command.trim();
    if command.is_empty() {
        return Err(format!("mcp stdio server {:?} 未配置 command", config.name));
    }
    if command.contains('/') || command.contains('\\') {
        return Ok(command.to_owned());
    }
    // The process PATH first, the way exec.LookPath answers.
    let process_env: Vec<String> = std::env::vars()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    if let Some(resolved) = look_path_in_env(command, &process_env) {
        return Ok(resolved);
    }
    if cfg!(windows) {
        let mut env = process_env.clone();
        for (key, value) in &config.env {
            env.push(format!("{key}={value}"));
        }
        let fallback = windows_fallback_path(&env);
        if !fallback.is_empty() {
            let current = env_lookup(&env, "PATH").unwrap_or_default();
            let candidate_env = set_env_value(&env, "PATH", &merge_path_lists(&fallback, &current));
            if let Some(resolved) = look_path_in_env(command, &candidate_env) {
                return Ok(resolved);
            }
        }
    }
    Err(format!(
        "mcp stdio server {:?}: 命令 {command:?} 不在 PATH 中。请使用命令的绝对路径，或在 MCP 配置的 env 中设置 PATH",
        config.name
    ))
}
