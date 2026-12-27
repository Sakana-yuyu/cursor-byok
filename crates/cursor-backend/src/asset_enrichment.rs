//! Merging scanned assets into a request's context before history is
//! written (Go `backend/forwarder/asset_enrichment.go` and the descriptor
//! half of `mcp_scanner.go`).
//!
//! Scanned skills only feed the compiler's sparse activation; the scanned
//! MCP servers still ride the request-context replay chain. Nothing the
//! client sent is overwritten: descriptors merge by server identifier,
//! and a workspace configuration wins over a user one with the same name.

use cursor_proto::agent::v1::{McpDescriptor, McpFileSystemOptions, RequestContext};

use crate::mcp_registry::Registry;
use crate::mcp_scanner::{self, McpServerConfig};

/// The descriptor a scanned server becomes (Go `buildMCPDescriptor`):
/// name, identifier, the folder it runs in and the use hint — no tools,
/// those come from the runtime.
pub fn build_mcp_descriptor(config: &McpServerConfig) -> McpDescriptor {
    let mut descriptor = McpDescriptor {
        server_name: if config.name.trim().is_empty() {
            config.identifier.clone()
        } else {
            config.name.clone()
        },
        server_identifier: config.identifier.clone(),
        ..Default::default()
    };
    let folder = config.cwd.trim();
    if !folder.is_empty() {
        descriptor.folder_path = Some(folder.to_owned());
    }
    let hint = mcp_scanner::build_use_hint(config);
    if !hint.is_empty() {
        descriptor.server_use_instructions = Some(hint);
    }
    descriptor
}

/// One model-visible identifier per server: a workspace configuration
/// overrides a user configuration with the same identifier, the first one
/// otherwise (Go `effectiveMCPServerConfigs`).
pub fn effective_mcp_server_configs(configs: &[McpServerConfig]) -> Vec<McpServerConfig> {
    let mut result: Vec<McpServerConfig> = Vec::new();
    let mut index_by_identifier: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for config in configs {
        let identifier = config.identifier.trim().to_lowercase();
        if identifier.is_empty() {
            continue;
        }
        match index_by_identifier.get(&identifier) {
            None => {
                index_by_identifier.insert(identifier, result.len());
                result.push(config.clone());
            }
            Some(&index) => {
                if result[index].scope != mcp_scanner::McpConfigScope::Workspace
                    && config.scope == mcp_scanner::McpConfigScope::Workspace
                {
                    result[index] = config.clone();
                }
            }
        }
    }
    result
}

/// The descriptors of the enabled configs, with the tools a connected
/// runtime reported (Go `mcpDescriptorsWithRuntime`). A server whose
/// runtime never connected still describes itself — just without tools.
pub fn mcp_descriptors_with_runtime(
    configs: &[McpServerConfig],
    registry: Option<&Registry>,
) -> Vec<McpDescriptor> {
    let configs = effective_mcp_server_configs(configs);
    let mut tools: std::collections::HashMap<
        String,
        Vec<cursor_proto::agent::v1::McpToolDescriptor>,
    > = std::collections::HashMap::new();
    if let Some(registry) = registry {
        for config in &configs {
            if let Some(descriptor) = registry.descriptor(&config.runtime_scope, &config.identifier)
            {
                tools.insert(
                    mcp_scanner::runtime_entry_key(
                        &config.runtime_scope,
                        &descriptor.server_identifier,
                    ),
                    descriptor.tools.clone(),
                );
            }
        }
    }
    let mut output = Vec::new();
    for config in &configs {
        if !config.enabled {
            continue;
        }
        let mut descriptor = build_mcp_descriptor(config);
        if let Some(server_tools) = tools.get(&mcp_scanner::runtime_entry_key(
            &config.runtime_scope,
            &config.identifier,
        )) && !server_tools.is_empty()
        {
            descriptor.tools = server_tools.clone();
        }
        output.push(descriptor);
    }
    output
}

/// The scanned servers merged into the context's MCP file-system options:
/// appended after what the client sent, deduplicated by identifier, the
/// workspace root filled in when empty (Go `mergeScannedMCPDescriptors`).
pub fn merge_scanned_mcp_descriptors(
    context: &mut RequestContext,
    servers: &[McpDescriptor],
    workspace_root: &str,
) {
    let mut existing: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(options) = context.mcp_file_system_options.as_ref() {
        for descriptor in &options.mcp_descriptors {
            let key = descriptor_key(descriptor);
            if !key.is_empty() {
                existing.insert(key);
            }
        }
    }
    let mut appended = Vec::new();
    for server in servers {
        let key = descriptor_key(server);
        if key.is_empty() || existing.contains(&key) {
            continue;
        }
        existing.insert(key);
        appended.push(server.clone());
    }
    if appended.is_empty() {
        return;
    }
    if context.mcp_file_system_options.is_none() {
        context.mcp_file_system_options = Some(McpFileSystemOptions::default());
    }
    let options = context.mcp_file_system_options.as_mut().unwrap();
    options.enabled = true;
    if !workspace_root.is_empty() && options.workspace_project_dir.trim().is_empty() {
        options.workspace_project_dir = workspace_root.to_owned();
    }
    options.mcp_descriptors.extend(appended);
}

fn descriptor_key(descriptor: &McpDescriptor) -> String {
    let key = descriptor.server_identifier.trim().to_lowercase();
    if !key.is_empty() {
        return key;
    }
    descriptor.server_name.trim().to_lowercase()
}

/// The workspace root is preserved into the context so the prompt renders
/// the MCP root even when the scan finds nothing (Go
/// `preserveRequestContextWorkspaceRoot`).
pub fn preserve_request_context_workspace_root(context: &mut RequestContext, workspace_root: &str) {
    let workspace_root = workspace_root.trim();
    if workspace_root.is_empty() {
        return;
    }
    if context.mcp_file_system_options.is_none() {
        context.mcp_file_system_options = Some(McpFileSystemOptions::default());
    }
    context
        .mcp_file_system_options
        .as_mut()
        .unwrap()
        .workspace_project_dir = workspace_root.to_owned();
}

/// The scopes the runtime replaces for a workspace: the user scope first,
/// the workspace scope when it differs (Go `mcpRuntimeTargetScopes`).
pub fn mcp_runtime_target_scopes(workspace_root: &str) -> Vec<String> {
    let user = mcp_scanner::runtime_scope("");
    let mut scopes = vec![user.clone()];
    let workspace = mcp_scanner::runtime_scope(workspace_root);
    if workspace != user {
        scopes.push(workspace);
    }
    scopes
}

/// Replace the user and current-workspace runtime views from a scan (Go
/// `SyncMCPRuntimeForWorkspace`).
pub fn sync_mcp_runtime_for_workspace(
    registry: &Registry,
    workspace_root: &str,
    configs: &[McpServerConfig],
) {
    let mut by_scope: std::collections::HashMap<String, Vec<McpServerConfig>> =
        std::collections::HashMap::new();
    for config in configs {
        let scope = mcp_scanner::normalize_runtime_scope(&config.runtime_scope);
        let mut config = config.clone();
        config.runtime_scope = scope.clone();
        by_scope.entry(scope).or_default().push(config);
    }
    for scope in mcp_runtime_target_scopes(workspace_root) {
        registry.replace_scope(&scope, by_scope.get(&scope).cloned().unwrap_or_default());
    }
}
