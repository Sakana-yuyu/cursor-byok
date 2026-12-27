//! The production MCP runtime a delegated worker's tool execution talks to.
//!
//! Go's `executeLocalDelegatedTool` calls `service.mcpRuntime` directly: the
//! scope is `MCPRuntimeScope(workspaceHint)` resolved through the registry's
//! user-scope fallback, and the capability operations auto-connect through
//! the registry's cooldown. The Rust worker loop is synchronous on a
//! blocking thread, so the registry's async operations are driven on the
//! runtime handle — the same pattern `delegated_runner` uses for model
//! calls. The handle is a cheap clone of the runtime the whole process
//! shares, so the factory wiring may capture it wherever it is built.

use std::sync::Arc;

use serde_json::Value;
use tokio::runtime::Handle;

use crate::delegated_exec::McpRuntime;
use crate::mcp_registry::Registry;
use crate::mcp_scanner::runtime_scope;

/// `delegated_exec::McpRuntime` over the real runtime registry.
pub struct RegistryMcpRuntime {
    registry: Arc<Registry>,
    handle: Handle,
}

impl RegistryMcpRuntime {
    pub fn new(registry: Arc<Registry>, handle: Handle) -> Self {
        RegistryMcpRuntime { registry, handle }
    }
}

/// The `delegation_local` worker hooks take a factory of boxed runtimes;
/// this is the production one. The handle is captured once — every worker
/// runs on the same runtime, and blocking threads resolve `Handle::current`
/// to it anyway.
pub fn factory(
    registry: Arc<Registry>,
    handle: Handle,
) -> Arc<dyn Fn() -> Box<dyn McpRuntime> + Send + Sync> {
    Arc::new(move || Box::new(RegistryMcpRuntime::new(registry.clone(), handle.clone())))
}

impl McpRuntime for RegistryMcpRuntime {
    fn resolve_scope(&self, workspace_hint: &str, server: &str) -> String {
        self.registry
            .resolve_scope(&runtime_scope(workspace_hint), server)
    }

    fn call_tool(
        &mut self,
        scope: &str,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Result<Value, String> {
        self.handle
            .block_on(self.registry.call_tool(scope, server, tool, arguments))
    }

    /// Go marshals the registry's `[]*mcp.Resource` as a bare JSON array, so
    /// the page-merged list becomes one array value here.
    fn list_resources(&mut self, scope: &str, server: &str) -> Result<Value, String> {
        let resources = self
            .handle
            .block_on(self.registry.list_resources(scope, server))?;
        Ok(Value::Array(resources))
    }

    fn read_resource(&mut self, scope: &str, server: &str, uri: &str) -> Result<Value, String> {
        self.handle
            .block_on(self.registry.read_resource(scope, server, uri))
    }
}
