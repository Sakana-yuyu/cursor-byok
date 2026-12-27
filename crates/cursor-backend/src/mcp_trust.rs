//! The user's approval of a workspace MCP server. A workspace file can start
//! programs, so it only runs after the user has approved this exact
//! definition; a change to what it launches asks again. Credential values are
//! left out, so a rotated token does not undo an approval.

use sha2::{Digest, Sha256};

use crate::config::McpTrustRecord;
use crate::go_path;
use crate::mcp_scanner::{
    McpConfigScope, McpServerConfig, command_basename, config_scope_kind, normalize_runtime_scope,
    source_kind, transport_kind, url_origin,
};
use crate::model::go_json::quote;
use crate::skill_store::go_lower;

pub const FINGERPRINT_VERSION: &str = "mcp-trust-v1";
pub const REQUIRED_CODE: &str = "mcp_workspace_trust_required";
pub const REQUIRED_ACTION: &str = "grant_mcp_workspace_trust";

/// What the user must approve before the server can connect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustRequired {
    pub runtime_scope: String,
    pub identifier: String,
    pub fingerprint: String,
    pub source_path: String,
    pub command_preview: String,
    pub trust_argument_count: usize,
    pub url_origin: String,
    pub cwd: String,
}

impl std::fmt::Display for TrustRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{REQUIRED_CODE}: workspace MCP server {:?} requires explicit trust before it can connect",
            self.identifier
        )
    }
}

impl std::error::Error for TrustRequired {}

/// What is shown to the user for review.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustPreview {
    pub source_path: String,
    pub command_preview: String,
    pub trust_argument_count: usize,
    pub url_origin: String,
    pub cwd: String,
}

fn normalize_identifier(identifier: &str) -> String {
    go_lower(identifier.trim())
}

/// An absolute, slash-separated path; lower case on Windows.
fn normalize_path(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    let mut value = go_path::abs(value).unwrap_or_else(|| value.to_string());
    value = go_path::clean(&value);
    if cfg!(windows) {
        value = value.replace('\\', "/");
        value = go_lower(&value);
    }
    value
}

/// Sorted, de-duplicated names; none when there are none.
fn normalized_names<'a>(names: impl Iterator<Item = &'a String>, fold_case: bool) -> Vec<String> {
    let mut seen: Vec<String> = names
        .map(|name| {
            let name = name.trim();
            if fold_case {
                go_lower(name)
            } else {
                name.to_string()
            }
        })
        .filter(|name| !name.is_empty())
        .collect();
    seen.sort();
    seen.dedup();
    seen
}

pub fn build_preview(config: &McpServerConfig) -> TrustPreview {
    TrustPreview {
        source_path: normalize_path(&config.config_path),
        command_preview: command_basename(&config.command),
        trust_argument_count: config.args.len(),
        url_origin: url_origin(&config.url),
        cwd: normalize_path(&config.cwd),
    }
}

fn string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|v| quote(v, true)).collect();
    format!("[{}]", items.join(","))
}

/// A stable identity of what the server launches or connects to.
pub fn fingerprint(config: &McpServerConfig) -> String {
    let header_names = normalized_names(config.headers.keys(), true);
    let env_names = normalized_names(config.env.keys(), false);
    let payload = format!(
        "{{\"schemaVersion\":1,\"identifier\":{},\"source\":{},\"configPath\":{},\"scope\":{},\"runtimeScope\":{},\"transport\":{},\"command\":{},\"args\":{},\"cwd\":{},\"urlOrigin\":{},\"headerNames\":{},\"envNames\":{}}}",
        quote(&normalize_identifier(&config.identifier), true),
        quote(source_kind(&config.source), true),
        quote(&normalize_path(&config.config_path), true),
        quote(config_scope_kind(config.scope), true),
        quote(&normalize_runtime_scope(&config.runtime_scope), true),
        quote(transport_kind(&config.transport), true),
        quote(&normalize_path(&config.command), true),
        if config.args.is_empty() {
            "null".to_string()
        } else {
            string_array(&config.args)
        },
        quote(&normalize_path(&config.cwd), true),
        quote(&url_origin(&config.url), true),
        if header_names.is_empty() {
            "null".to_string()
        } else {
            string_array(&header_names)
        },
        if env_names.is_empty() {
            "null".to_string()
        } else {
            string_array(&env_names)
        },
    );
    format!(
        "{FINGERPRINT_VERSION}:sha256:{}",
        hex::encode(Sha256::digest(payload.as_bytes()))
    )
}

fn workspace_trust_required(config: &McpServerConfig) -> bool {
    config.scope == McpConfigScope::Workspace
}

/// The approval key for a workspace server; user servers have none.
pub fn new_record(config: &McpServerConfig) -> Result<McpTrustRecord, String> {
    if !workspace_trust_required(config) {
        return Err("MCP trust records only apply to workspace-scoped servers".into());
    }
    let identifier = normalize_identifier(&config.identifier);
    if identifier.is_empty() {
        return Err("mcp server identifier is required for a trust record".into());
    }
    Ok(McpTrustRecord {
        runtime_scope: normalize_runtime_scope(&config.runtime_scope),
        identifier,
        fingerprint: fingerprint(config),
    })
}

/// Fine for a user server; a workspace server needs a record that matches
/// exactly.
pub fn require_trust(
    config: &McpServerConfig,
    records: &[McpTrustRecord],
) -> Result<(), TrustFailure> {
    if !workspace_trust_required(config) {
        return Ok(());
    }
    let required = new_record(config).map_err(TrustFailure::Invalid)?;
    for record in records {
        if normalize_runtime_scope(&record.runtime_scope) == required.runtime_scope
            && normalize_identifier(&record.identifier) == required.identifier
            && record.fingerprint.trim() == required.fingerprint
        {
            return Ok(());
        }
    }
    let preview = build_preview(config);
    Err(TrustFailure::Required(Box::new(TrustRequired {
        runtime_scope: required.runtime_scope,
        identifier: required.identifier,
        fingerprint: required.fingerprint,
        source_path: preview.source_path,
        command_preview: preview.command_preview,
        trust_argument_count: preview.trust_argument_count,
        url_origin: preview.url_origin,
        cwd: preview.cwd,
    })))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustFailure {
    Invalid(String),
    Required(Box<TrustRequired>),
}
