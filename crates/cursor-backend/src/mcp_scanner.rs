//! Finds the MCP servers that coding tools have configured, read-only: the
//! files are parsed, nothing is started and nothing is fetched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::go_path;
use crate::go_url;
use crate::skill_store::{go_lower, source_enabled};

/// Which kind of file a server was found in.
pub const SOURCES: [&str; 10] = [
    "cursor", "claude", "shared", "zcode", "codex", "gemini", "copilot", "cline", "windsurf",
    "vscode",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpConfigScope {
    #[default]
    User,
    Workspace,
    /// Not produced by the scanner; Go keeps any text here.
    Other,
}

impl McpConfigScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Workspace => "workspace",
            Self::Other => "other",
        }
    }
}

/// One discovered server, with the parts that hold secrets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServerConfig {
    pub identifier: String,
    pub name: String,
    pub source: String,
    pub config_path: String,
    pub scope: McpConfigScope,
    pub transport: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub configured_enabled: bool,
    pub enabled: bool,
    pub runtime_scope: String,
}

#[derive(Debug, Clone, Default)]
pub struct McpScanSettings {
    pub enabled: bool,
    pub sources: Option<HashMap<String, bool>>,
    pub disabled_servers: Option<HashMap<String, bool>>,
}

/// A server as the formats describe it, with the differences between tools
/// smoothed out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NormalizedServer {
    pub server_name: String,
    pub server_identifier: String,
    pub transport: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub cwd: String,
    pub enabled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Json,
    ZCode,
    VsCode,
    Toml,
}

#[derive(Debug, Clone)]
pub struct ConfigFile {
    pub path: String,
    pub source: &'static str,
    pub scope: McpConfigScope,
    format: Format,
}

fn windows() -> bool {
    cfg!(windows)
}

/// The identity of the user's or a workspace's set of servers.
pub fn runtime_scope(workspace_root: &str) -> String {
    let root = workspace_root.trim();
    if root.is_empty() {
        return "user".into();
    }
    let root = go_path::abs(root).unwrap_or_else(|| root.to_string());
    let mut root = go_path::clean(&root);
    if windows() {
        root = root.replace('\\', "/");
    }
    if windows() {
        root = go_lower(&root);
    }
    format!("workspace:{root}")
}

/// A scope as the registry spells it.
pub fn normalize_runtime_scope(scope: &str) -> String {
    let scope = scope.trim();
    if scope.is_empty() {
        return runtime_scope("");
    }
    if go_lower(scope) == go_lower(&runtime_scope("")) {
        return runtime_scope("");
    }
    const PREFIX: &str = "workspace:";
    if go_lower(scope).starts_with(PREFIX) {
        let root = scope[PREFIX.len()..].trim();
        if root.is_empty() {
            return PREFIX.into();
        }
        return runtime_scope(root);
    }
    scope.to_string()
}

pub fn runtime_entry_key(scope: &str, identifier: &str) -> String {
    format!(
        "{}\0{}",
        normalize_runtime_scope(scope),
        go_lower(identifier.trim())
    )
}

fn join(parts: &[&str]) -> String {
    go_path::join(parts)
}

/// Where Cline keeps its settings, when the file exists.
fn cline_settings_path(home: Option<&str>) -> Option<String> {
    let home = home?.trim();
    if home.is_empty() {
        return None;
    }
    [
        join(&[
            home,
            "AppData",
            "Roaming",
            "Code",
            "User",
            "globalStorage",
            "saoudrizwan.claude-dev",
            "settings",
            "cline_mcp_settings.json",
        ]),
        join(&[
            home,
            ".cline",
            "data",
            "settings",
            "cline_mcp_settings.json",
        ]),
    ]
    .into_iter()
    .find(|candidate| Path::new(candidate).exists())
}

/// The files to read, by priority.
pub fn ordered_config_files(home: Option<&str>, workspace_root: &str) -> Vec<ConfigFile> {
    let home = home.map(str::trim).filter(|h| !h.is_empty());
    let ws = workspace_root.trim();
    let mut files = Vec::new();
    let mut add = |path: String, source, scope, format| {
        if !path.trim().is_empty() {
            files.push(ConfigFile {
                path,
                source,
                scope,
                format,
            });
        }
    };
    use Format::*;
    use McpConfigScope::{User, Workspace};
    if !ws.is_empty() {
        add(
            join(&[ws, ".cursor", "mcp.json"]),
            "cursor",
            Workspace,
            Json,
        );
    }
    if let Some(h) = home {
        add(join(&[h, ".cursor", "mcp.json"]), "cursor", User, Json);
    }
    if !ws.is_empty() {
        add(join(&[ws, ".mcp.json"]), "claude", Workspace, Json);
    }
    if let Some(h) = home {
        add(join(&[h, ".claude.json"]), "claude", User, Json);
        add(join(&[h, ".claude", "settings.json"]), "claude", User, Json);
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".agents", "mcp.json"]),
            "shared",
            Workspace,
            Json,
        );
    }
    if let Some(h) = home {
        add(join(&[h, ".agents", "mcp.json"]), "shared", User, Json);
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".zcode", "config.json"]),
            "zcode",
            Workspace,
            ZCode,
        );
        add(join(&[ws, "zcode.json"]), "zcode", Workspace, ZCode);
    }
    if let Some(h) = home {
        add(
            join(&[h, ".zcode", "cli", "config.json"]),
            "zcode",
            User,
            ZCode,
        );
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".codex", "config.toml"]),
            "codex",
            Workspace,
            Toml,
        );
    }
    if let Some(h) = home {
        add(join(&[h, ".codex", "config.toml"]), "codex", User, Toml);
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".gemini", "settings.json"]),
            "gemini",
            Workspace,
            Json,
        );
    }
    if let Some(h) = home {
        add(join(&[h, ".gemini", "settings.json"]), "gemini", User, Json);
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".github", "mcp.json"]),
            "copilot",
            Workspace,
            Json,
        );
    }
    if let Some(cline) = cline_settings_path(home) {
        add(cline, "cline", User, Json);
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".windsurf", "mcp_config.json"]),
            "windsurf",
            Workspace,
            Json,
        );
    }
    if let Some(h) = home {
        add(
            join(&[h, ".codeium", "windsurf", "mcp_config.json"]),
            "windsurf",
            User,
            Json,
        );
    }
    if !ws.is_empty() {
        add(
            join(&[ws, ".vscode", "mcp.json"]),
            "vscode",
            Workspace,
            VsCode,
        );
    }
    if let Some(h) = home {
        add(join(&[h, ".vscode", "mcp.json"]), "vscode", User, VsCode);
    }
    files
}

fn parse_file(format: Format, data: &[u8]) -> Result<BTreeMap<String, NormalizedServer>, String> {
    match format {
        Format::Json => parse_json_under_key(data, "mcpServers"),
        Format::VsCode => parse_json_under_key(data, "servers"),
        Format::ZCode => parse_zcode_json(data),
        Format::Toml => Ok(parse_codex_toml(data)),
    }
}

fn root_object(data: &[u8]) -> Result<Map<String, Value>, String> {
    match serde_json::from_slice::<Value>(data).map_err(|e| e.to_string())? {
        Value::Object(map) => Ok(map),
        // Go reads `null` into a map as empty.
        Value::Null => Ok(Map::new()),
        _ => Err("not an object".into()),
    }
}

fn server_map(value: &Value) -> Result<BTreeMap<String, NormalizedServer>, String> {
    let object = match value {
        Value::Object(map) => map,
        Value::Null => return Ok(BTreeMap::new()),
        _ => return Err("not an object".into()),
    };
    let mut out = BTreeMap::new();
    for (name, raw) in object {
        let raw = match raw {
            Value::Object(map) => map.clone(),
            Value::Null => Map::new(),
            _ => return Err("server is not an object".into()),
        };
        out.insert(name.clone(), normalize_one(name, &raw));
    }
    Ok(out)
}

/// `{ "<key>": { ... } }` at the top (Cursor, Claude, Cline, Windsurf,
/// shared; VS Code uses `servers`).
pub fn parse_json_under_key(
    data: &[u8],
    key: &str,
) -> Result<BTreeMap<String, NormalizedServer>, String> {
    let root = root_object(data)?;
    match root.get(key) {
        Some(raw) => server_map(raw),
        None => Ok(BTreeMap::new()),
    }
}

/// `{ "mcp": { "servers": { ... } } }`, as ZCode writes it.
pub fn parse_zcode_json(data: &[u8]) -> Result<BTreeMap<String, NormalizedServer>, String> {
    let root = root_object(data)?;
    let Some(mcp) = root.get("mcp") else {
        return Ok(BTreeMap::new());
    };
    let mcp = match mcp {
        Value::Object(map) => map.clone(),
        Value::Null => Map::new(),
        _ => return Err("not an object".into()),
    };
    match mcp.get("servers") {
        Some(raw) => server_map(raw),
        None => Ok(BTreeMap::new()),
    }
}

fn string_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

fn string_slice(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// The first value that is there and not `null`.
fn first_present(values: [Option<&Value>; 2]) -> Option<&Value> {
    values.into_iter().flatten().find(|v| !v.is_null())
}

/// Smooths over the differences between tools: `environment` for `env`,
/// `http_headers` for `headers`, `enable` for `enabled`.
pub fn normalize_one(name: &str, raw: &Map<String, Value>) -> NormalizedServer {
    let mut server = NormalizedServer {
        server_name: name.to_string(),
        server_identifier: name.to_string(),
        enabled: true,
        ..Default::default()
    };
    if let Some(kind) = string_of(raw.get("type")) {
        server.transport = normalize_transport(kind);
    }
    if let Some(command) = string_of(raw.get("command")) {
        server.command = command.trim().to_string();
    }
    server.args = string_slice(raw.get("args"));
    server.env = string_map(first_present([raw.get("env"), raw.get("environment")]));
    if let Some(url) = string_of(raw.get("url")) {
        server.url = url.trim().to_string();
    }
    server.headers = string_map(first_present([raw.get("headers"), raw.get("http_headers")]));
    if let Some(cwd) = string_of(raw.get("cwd")) {
        server.cwd = cwd.trim().to_string();
    }
    if server.transport.is_empty() {
        if !server.command.is_empty() {
            server.transport = "stdio".into();
        } else if !server.url.is_empty() {
            server.transport = "http".into();
        }
    }
    for (key, disables_when) in [("enabled", false), ("enable", false), ("disabled", true)] {
        if raw.get(key).and_then(Value::as_bool) == Some(disables_when) {
            server.enabled = false;
        }
    }
    server
}

pub fn normalize_transport(kind: &str) -> String {
    let lowered = go_lower(kind.trim());
    match lowered.as_str() {
        "streamable-http" | "streamable_http" | "streamablehttp" | "remote" => "http".into(),
        _ => lowered,
    }
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let index = line.find('=').filter(|&i| i > 0)?;
    Some((line[..index].trim(), line[index + 1..].trim()))
}

fn unquote_toml(text: &str) -> String {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return text[1..text.len() - 1].to_string();
        }
    }
    text.to_string()
}

fn toml_bool(text: &str) -> Option<bool> {
    match go_lower(text.trim()).as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn toml_string_array(text: &str) -> Vec<String> {
    let text = text.trim();
    let text = text.strip_suffix(']').unwrap_or(text);
    let text = text.strip_prefix('[').unwrap_or(text);
    if text.trim().is_empty() {
        return Vec::new();
    }
    text.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(unquote_toml)
        .collect()
}

fn toml_inline_table(text: &str) -> Option<Map<String, Value>> {
    let text = text.trim();
    let text = text.strip_suffix('}').unwrap_or(text);
    let text = text.strip_prefix('{').unwrap_or(text);
    if text.trim().is_empty() {
        return None;
    }
    let mut out = Map::new();
    for pair in text.split(',') {
        let Some(index) = pair.find('=').filter(|&i| i > 0) else {
            continue;
        };
        let key = pair[..index].trim().trim_matches(['"', '\'']);
        out.insert(
            key.to_string(),
            Value::from(unquote_toml(&pair[index + 1..])),
        );
    }
    Some(out)
}

/// Reads the `[mcp_servers.<name>]` tables of Codex's `config.toml`, line by
/// line: only what is needed, no TOML library.
pub fn parse_codex_toml(data: &[u8]) -> BTreeMap<String, NormalizedServer> {
    let text = String::from_utf8_lossy(data);
    let mut servers: BTreeMap<String, NormalizedServer> = BTreeMap::new();
    let mut current = String::new();
    let mut table = String::new();
    let mut fields = Map::new();

    fn flush(
        servers: &mut BTreeMap<String, NormalizedServer>,
        current: &mut String,
        table: &mut String,
        fields: &mut Map<String, Value>,
    ) {
        if current.is_empty() {
            return;
        }
        servers
            .entry(current.clone())
            .or_insert_with(|| normalize_one(current, fields));
        current.clear();
        table.clear();
        *fields = Map::new();
    }

    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let header = line[1..line.len() - 1].trim();
            if let Some(rest) = header.strip_prefix("mcp_servers.") {
                let remainder = rest.trim();
                let mut server_name = remainder.to_string();
                let mut table_name = "";
                for candidate in ["http_headers", "headers", "env"] {
                    if let Some(prefix) = remainder.strip_suffix(&format!(".{candidate}")) {
                        server_name = prefix.trim().to_string();
                        table_name = candidate;
                        break;
                    }
                }
                if server_name.is_empty() {
                    flush(&mut servers, &mut current, &mut table, &mut fields);
                    continue;
                }
                if current != server_name {
                    flush(&mut servers, &mut current, &mut table, &mut fields);
                    current = server_name;
                    fields = Map::new();
                }
                table = go_lower(table_name);
                continue;
            }
            flush(&mut servers, &mut current, &mut table, &mut fields);
            continue;
        }
        if current.is_empty() {
            continue;
        }
        let Some((key, value)) = split_key_value(line) else {
            continue;
        };
        if matches!(table.as_str(), "env" | "headers" | "http_headers") {
            let field = if table == "env" { "env" } else { "headers" };
            let entry = fields
                .entry(field.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(map) = entry {
                map.insert(
                    key.trim().trim_matches(['"', '\'']).to_string(),
                    Value::from(unquote_toml(value)),
                );
            }
            continue;
        }
        match go_lower(key).as_str() {
            "command" => {
                fields.insert("command".into(), Value::from(unquote_toml(value)));
            }
            "url" => {
                fields.insert("url".into(), Value::from(unquote_toml(value)));
            }
            "cwd" => {
                fields.insert("cwd".into(), Value::from(unquote_toml(value)));
            }
            "type" => {
                fields.insert("type".into(), Value::from(unquote_toml(value)));
            }
            "args" => {
                fields.insert("args".into(), Value::from(toml_string_array(value)));
            }
            "env" => {
                if let Some(map) = toml_inline_table(value) {
                    fields.insert("env".into(), Value::Object(map));
                }
            }
            "headers" | "http_headers" => {
                if let Some(map) = toml_inline_table(value) {
                    fields.insert("headers".into(), Value::Object(map));
                }
            }
            lowered @ ("enabled" | "enable") => {
                if let Some(flag) = toml_bool(value) {
                    fields.insert(lowered.into(), Value::Bool(flag));
                }
            }
            _ => {}
        }
    }
    flush(&mut servers, &mut current, &mut table, &mut fields);
    servers.retain(|_, s| !(s.transport.is_empty() && s.command.is_empty() && s.url.is_empty()));
    servers
}

pub fn first_non_empty(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| v.trim())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn bool_map_contains(values: Option<&HashMap<String, bool>>, key: &str) -> bool {
    values
        .and_then(|map| map.get(&go_lower(key.trim())))
        .copied()
        .unwrap_or(false)
}

/// Reads every config file and merges the servers: the first file to name a
/// server in a scope wins.
pub fn scan_configs(
    home: Option<&str>,
    workspace_root: &str,
    settings: &McpScanSettings,
) -> Vec<McpServerConfig> {
    let workspace_scope = runtime_scope(workspace_root);
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for file in ordered_config_files(home, workspace_root) {
        if !source_enabled(settings.sources.as_ref(), file.source) {
            continue;
        }
        let Ok(data) = std::fs::read(&file.path) else {
            continue;
        };
        let Ok(servers) = parse_file(file.format, &data) else {
            continue;
        };
        for (name, server) in servers {
            let identifier =
                first_non_empty(&[&server.server_identifier, &server.server_name, &name]);
            if identifier.is_empty() {
                continue;
            }
            let scope = if file.scope == McpConfigScope::Workspace {
                workspace_scope.clone()
            } else {
                runtime_scope("")
            };
            if !seen.insert(runtime_entry_key(&scope, &identifier)) {
                continue;
            }
            merged.push(McpServerConfig {
                name: first_non_empty(&[&server.server_name, &identifier]),
                source: file.source.to_string(),
                config_path: file.path.clone(),
                scope: file.scope,
                transport: first_non_empty(&[&server.transport, "stdio"]),
                command: server.command,
                args: server.args,
                env: server.env,
                cwd: server.cwd,
                url: server.url,
                headers: server.headers,
                configured_enabled: server.enabled,
                enabled: settings.enabled
                    && server.enabled
                    && !bool_map_contains(settings.disabled_servers.as_ref(), &identifier),
                runtime_scope: scope,
                identifier,
            });
        }
    }
    merged
}

/// One identifier per model-visible name; a workspace server replaces a user
/// server of the same name.
pub fn effective_configs(configs: &[McpServerConfig]) -> Vec<McpServerConfig> {
    let mut result: Vec<McpServerConfig> = Vec::new();
    let mut index_by_identifier: HashMap<String, usize> = HashMap::new();
    for config in configs {
        let identifier = go_lower(config.identifier.trim());
        if identifier.is_empty() {
            continue;
        }
        match index_by_identifier.get(&identifier) {
            None => {
                index_by_identifier.insert(identifier, result.len());
                result.push(config.clone());
            }
            Some(&index) => {
                if result[index].scope != McpConfigScope::Workspace
                    && config.scope == McpConfigScope::Workspace
                {
                    result[index] = config.clone();
                }
            }
        }
    }
    result
}

/// A URL with no credentials, query or fragment.
pub fn redact_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = go_url::parse(trimmed)
        && !parsed.scheme.is_empty()
    {
        parsed.has_user = false;
        parsed.raw_query.clear();
        parsed.force_query = false;
        parsed.fragment.clear();
        return parsed.render();
    }
    let mut text = trimmed;
    if let Some(i) = text.find('?') {
        text = &text[..i];
    }
    if let Some(i) = text.find('#') {
        text = &text[..i];
    }
    if let Some(scheme) = text.find("://") {
        let rest = &text[scheme + 3..];
        if let Some(at) = rest.rfind('@') {
            return format!("{}{}", &text[..scheme + 3], &rest[at + 1..]);
        }
    }
    text.to_string()
}

fn path_base(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// The file name of a command, in lower case.
pub fn command_basename(command: &str) -> String {
    let normalized = command.trim().replace('\\', "/");
    if normalized.is_empty() {
        return String::new();
    }
    let base = path_base(&normalized);
    if base == "." || base == "/" {
        return String::new();
    }
    go_lower(base)
}

fn path_ext(path: &str) -> &str {
    for (i, c) in path.char_indices().rev() {
        if c == '/' {
            break;
        }
        if c == '.' {
            return &path[i..];
        }
    }
    ""
}

pub fn command_shape_class(command: &str) -> &'static str {
    let normalized = command.trim().replace('\\', "/");
    if normalized.is_empty() {
        return "";
    }
    match go_lower(path_ext(&normalized)).as_str() {
        "" => "executable",
        ".exe" | ".com" | ".bin" => "native",
        ".bat" | ".cmd" | ".ps1" | ".sh" | ".bash" | ".zsh" | ".fish" => "shell-script",
        ".js" | ".cjs" | ".mjs" | ".ts" | ".py" | ".pyw" | ".rb" | ".php" | ".pl" | ".lua" => {
            "script"
        }
        _ => "other",
    }
}

pub fn url_scheme_class(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "";
    }
    let Ok(parsed) = go_url::parse(trimmed) else {
        return "unknown";
    };
    match parsed.scheme.as_str() {
        "http" => "http",
        "https" => "https",
        "ws" | "wss" => "websocket",
        "file" | "unix" => "local",
        "" => "unknown",
        _ => "other",
    }
}

/// `scheme://host[:port]` of a URL, without the default port; empty when
/// there is none.
pub fn url_origin(raw: &str) -> String {
    let Ok(parsed) = go_url::parse(raw.trim()) else {
        return String::new();
    };
    if parsed.scheme.is_empty() || parsed.host.is_empty() {
        return String::new();
    }
    let scheme = parsed.scheme.clone();
    let host = go_lower(&String::from_utf8_lossy(&parsed.hostname()));
    let mut port = String::from_utf8_lossy(&parsed.port()).into_owned();
    if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
        port.clear();
    }
    let host = if !port.is_empty() {
        if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }
    } else if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    format!("{scheme}://{host}")
}

pub fn source_kind(source: &str) -> &str {
    if SOURCES.contains(&source) {
        source
    } else {
        "other"
    }
}

pub fn config_scope_kind(scope: McpConfigScope) -> &'static str {
    scope.as_str()
}

pub fn transport_kind(transport: &str) -> &'static str {
    match normalize_transport(transport).as_str() {
        "" | "stdio" => "stdio",
        "http" => "http",
        "sse" => "sse",
        _ => "other",
    }
}

fn runtime_scope_kind(config: &McpServerConfig) -> &'static str {
    if config.scope == McpConfigScope::Workspace
        || normalize_runtime_scope(&config.runtime_scope).starts_with("workspace:")
    {
        return "workspace";
    }
    "user"
}

/// A coarse, non-secret hash of a server's shape.
pub fn config_shape_fingerprint(config: &McpServerConfig) -> String {
    let command_class = command_shape_class(&config.command);
    let scheme_class = url_scheme_class(&config.url);
    let mut payload = format!(
        "{{\"schemaVersion\":3,\"sourceKind\":\"{}\",\"configScopeKind\":\"{}\",\"runtimeScopeKind\":\"{}\",\"transportKind\":\"{}\",\"hasCommand\":{}",
        source_kind(&config.source),
        config_scope_kind(config.scope),
        runtime_scope_kind(config),
        transport_kind(&config.transport),
        !config.command.trim().is_empty(),
    );
    if !command_class.is_empty() {
        payload.push_str(&format!(",\"commandClass\":\"{command_class}\""));
    }
    payload.push_str(&format!(
        ",\"argumentCount\":{},\"environmentCount\":{},\"headerCount\":{},\"hasCwd\":{},\"hasUrl\":{}",
        config.args.len(),
        config.env.len(),
        config.headers.len(),
        !config.cwd.trim().is_empty(),
        !config.url.trim().is_empty(),
    ));
    if !scheme_class.is_empty() {
        payload.push_str(&format!(",\"urlSchemeClass\":\"{scheme_class}\""));
    }
    payload.push_str(&format!(
        ",\"configuredEnabled\":{},\"enabled\":{}}}",
        config.configured_enabled, config.enabled
    ));
    format!("sha256:{}", hex::encode(Sha256::digest(payload.as_bytes())))
}

/// The one-line hint given to the model about a server whose tools are not
/// known yet.
pub fn build_use_hint(config: &McpServerConfig) -> String {
    let transport = if config.transport.trim().is_empty() {
        "stdio"
    } else {
        config.transport.trim()
    };
    let mut hint = format!(
        "MCP server \"{}\" ({transport})",
        first_non_empty(&[&config.name, &config.identifier])
    );
    if !config.command.is_empty() {
        hint.push_str(&format!(", command: {}", config.command));
    }
    if !config.url.is_empty() {
        hint.push_str(&format!(", url: {}", redact_url(&config.url)));
    }
    hint.push_str(
        ". 调用前请用 CallMcpTool 并在 server 字段填该 server 名；具体可用工具需在运行时发现。",
    );
    hint
}

// ------------------------------------------------------------- scan cache

use std::sync::Mutex;

/// Go `mcpScanFingerprint`: the scan inputs as text — whether scanning is
/// on, every config file as `source|path` with its mtime-size stamp
/// (`missing` when absent), then the source and disabled-server switches
/// sorted with lowercase keys.
pub fn scan_fingerprint(files: &[ConfigFile], settings: &McpScanSettings) -> String {
    let mut out = format!("enabled|{}\n", settings.enabled);
    for file in files {
        out.push_str(file.source);
        out.push('|');
        out.push_str(&file.path);
        match std::fs::metadata(&file.path) {
            Ok(info) => {
                let nanos = info
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0);
                out.push_str(&format!("{nanos}:{}", info.len()));
            }
            Err(_) => out.push_str("missing"),
        }
        out.push('\n');
    }
    append_bool_map(&mut out, "source", settings.sources.as_ref());
    append_bool_map(&mut out, "disabled", settings.disabled_servers.as_ref());
    out
}

fn append_bool_map(out: &mut String, prefix: &str, values: Option<&HashMap<String, bool>>) {
    let Some(values) = values else {
        return;
    };
    let mut normalized: BTreeMap<String, bool> = BTreeMap::new();
    for (key, value) in values {
        let key = go_lower(key.trim());
        if !key.is_empty() {
            normalized.insert(key, *value);
        }
    }
    for (key, value) in normalized {
        out.push_str(prefix);
        out.push('|');
        out.push_str(&key);
        out.push('|');
        out.push_str(if value { "true" } else { "false" });
        out.push('\n');
    }
}

struct CacheSlot {
    fingerprint: String,
    configs: Vec<McpServerConfig>,
}

static SCAN_CACHE: Mutex<Option<CacheSlot>> = Mutex::new(None);
static SCAN_RUN: Mutex<()> = Mutex::new(());

/// Go `ScanMCPServerConfigs`' caching: one fingerprinted scan is kept; the
/// double-checked run mutex keeps concurrent first scans from scanning
/// twice. Cached configs are cloned out.
pub fn scan_configs_cached(
    home: Option<&str>,
    workspace_root: &str,
    settings: &McpScanSettings,
) -> Vec<McpServerConfig> {
    let files = ordered_config_files(home, workspace_root);
    let fingerprint = scan_fingerprint(&files, settings);
    let cached = |fingerprint: &str| -> Option<Vec<McpServerConfig>> {
        let guard = SCAN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|slot| slot.fingerprint == fingerprint)
            .map(|slot| slot.configs.clone())
    };
    if let Some(configs) = cached(&fingerprint) {
        return configs;
    }
    let _run = SCAN_RUN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(configs) = cached(&fingerprint) {
        return configs;
    }
    let merged = scan_configs(home, workspace_root, settings);
    *SCAN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CacheSlot {
        fingerprint,
        configs: merged.clone(),
    });
    merged
}

/// `InvalidateMCPScanCache`: the management UI's rescan button.
pub fn invalidate_scan_cache() {
    *SCAN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
