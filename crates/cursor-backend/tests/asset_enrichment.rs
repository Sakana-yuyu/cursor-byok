//! The scanned-asset merge Go applies to a request context: descriptors
//! dedupe by identifier, workspace wins over user, nothing the client
//! sent is overwritten.

use cursor_backend::asset_enrichment::{
    build_mcp_descriptor, effective_mcp_server_configs, mcp_runtime_target_scopes,
    merge_scanned_mcp_descriptors, preserve_request_context_workspace_root,
};
use cursor_backend::mcp_scanner::{McpConfigScope, McpServerConfig};
use cursor_proto::agent::v1::{McpDescriptor, McpFileSystemOptions, RequestContext};

fn config(scope: McpConfigScope, identifier: &str) -> McpServerConfig {
    McpServerConfig {
        identifier: identifier.into(),
        name: identifier.into(),
        scope,
        enabled: true,
        ..Default::default()
    }
}

#[test]
fn workspace_config_overrides_user_config() {
    let mut workspace = config(McpConfigScope::Workspace, "fs");
    workspace.command = "workspace-binary".into();
    let mut user = config(McpConfigScope::User, "fs");
    user.command = "user-binary".into();
    let effective = effective_mcp_server_configs(&[user.clone(), workspace.clone()]);
    assert_eq!(effective.len(), 1);
    assert_eq!(
        effective[0].command, "workspace-binary",
        "the workspace configuration wins the shared identifier"
    );
    // Order does not matter.
    let effective = effective_mcp_server_configs(&[workspace, user]);
    assert_eq!(effective.len(), 1);
    assert_eq!(effective[0].command, "workspace-binary");
    // Two user configs keep the first.
    let mut other = config(McpConfigScope::User, "fs");
    other.command = "second".into();
    let effective = effective_mcp_server_configs(&[config(McpConfigScope::User, "fs"), other]);
    assert_eq!(effective.len(), 1);
}

#[test]
fn the_descriptor_carries_folder_and_hint() {
    let mut cfg = config(McpConfigScope::User, "github");
    cfg.cwd = " /repo ".into();
    cfg.command = "npx".into();
    let descriptor = build_mcp_descriptor(&cfg);
    assert_eq!(descriptor.server_name, "github");
    assert_eq!(descriptor.server_identifier, "github");
    assert_eq!(descriptor.folder_path.as_deref(), Some("/repo"));
    assert!(
        descriptor.server_use_instructions.is_some(),
        "a command-based server earns a use hint"
    );
}

#[test]
fn scanned_descriptors_merge_after_client_ones() {
    let mut context = RequestContext {
        mcp_file_system_options: Some(McpFileSystemOptions {
            mcp_descriptors: vec![McpDescriptor {
                server_identifier: "fs".into(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let scanned = vec![
        McpDescriptor {
            server_identifier: "FS".into(),
            ..Default::default()
        },
        McpDescriptor {
            server_identifier: "github".into(),
            ..Default::default()
        },
    ];
    merge_scanned_mcp_descriptors(&mut context, &scanned, "/repo");
    let options = context.mcp_file_system_options.as_ref().unwrap();
    assert_eq!(
        options.mcp_descriptors.len(),
        2,
        "the client's fs wins case-insensitively; only github is appended"
    );
    assert_eq!(options.mcp_descriptors[1].server_identifier, "github");
    assert!(options.enabled, "scanned servers enable the options");
    assert_eq!(options.workspace_project_dir, "/repo");
}

#[test]
fn a_workspace_root_the_client_set_is_not_overwritten() {
    let mut context = RequestContext {
        mcp_file_system_options: Some(McpFileSystemOptions {
            workspace_project_dir: "/client-root".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    merge_scanned_mcp_descriptors(
        &mut context,
        &[McpDescriptor {
            server_identifier: "github".into(),
            ..Default::default()
        }],
        "/scan-root",
    );
    assert_eq!(
        context
            .mcp_file_system_options
            .as_ref()
            .unwrap()
            .workspace_project_dir,
        "/client-root",
        "the merge only fills an empty root"
    );
}

#[test]
fn nothing_to_append_means_no_options_created() {
    let mut context = RequestContext::default();
    merge_scanned_mcp_descriptors(&mut context, &[], "/repo");
    assert!(
        context.mcp_file_system_options.is_none(),
        "an empty scan leaves the context untouched"
    );
    merge_scanned_mcp_descriptors(&mut context, &[McpDescriptor::default()], "/repo");
    assert!(
        context.mcp_file_system_options.is_none(),
        "a server with no identifier is skipped"
    );
}

#[test]
fn preserve_fills_the_root_even_without_servers() {
    let mut context = RequestContext::default();
    preserve_request_context_workspace_root(&mut context, "  /repo  ");
    assert_eq!(
        context
            .mcp_file_system_options
            .as_ref()
            .unwrap()
            .workspace_project_dir,
        "/repo"
    );
    // Blank roots preserve nothing.
    let mut empty = RequestContext::default();
    preserve_request_context_workspace_root(&mut empty, "   ");
    assert!(empty.mcp_file_system_options.is_none());
}

#[test]
fn runtime_scopes_list_user_first() {
    let scopes = mcp_runtime_target_scopes("");
    assert_eq!(scopes, vec!["user"], "no workspace root means only user");
    let scopes = mcp_runtime_target_scopes("/repo");
    assert_eq!(scopes.len(), 2);
    assert_eq!(scopes[0], "user");
    assert!(
        scopes[1].starts_with("workspace:"),
        "the workspace scope carries the root"
    );
}
