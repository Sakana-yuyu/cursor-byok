//! The production MCP runtime backing of delegated workers: scope
//! resolution with the user-scope fallback, capability operations through
//! the real registry (auto-connect included), and the synchronous surface
//! the blocking worker loop needs.

use std::sync::{Arc, Mutex};

use cursor_backend::delegated_exec::McpRuntime;
use cursor_backend::delegated_mcp::RegistryMcpRuntime;
use cursor_backend::mcp_registry::{Connected, Registry, Session};
use cursor_backend::mcp_scanner::{McpServerConfig, normalize_runtime_scope, runtime_scope};
use cursor_backend::supervisor_coordinator::BoxFuture;
use serde_json::{Value, json};

#[derive(Default)]
struct Scripted {
    tool_calls: Arc<Mutex<Vec<String>>>,
    tool_args: Arc<Mutex<Vec<Value>>>,
    resources: Arc<Mutex<Vec<Value>>>,
    read_uris: Arc<Mutex<Vec<String>>>,
}

impl Session for Scripted {
    fn close(&mut self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { None })
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> BoxFuture<'_, Result<Value, String>> {
        let calls = self.tool_calls.clone();
        let args = self.tool_args.clone();
        let name = name.to_owned();
        let arguments = arguments.clone();
        Box::pin(async move {
            calls.lock().unwrap().push(name);
            args.lock().unwrap().push(arguments);
            Ok(json!({"content": [{"type": "text", "text": "done"}]}))
        })
    }

    fn list_resources(
        &mut self,
        _: &str,
    ) -> BoxFuture<'_, Result<(Vec<Value>, Option<String>), String>> {
        let resources = self.resources.clone();
        Box::pin(async move { Ok((resources.lock().unwrap().clone(), None)) })
    }

    fn read_resource(&mut self, uri: &str) -> BoxFuture<'_, Result<Value, String>> {
        let uris = self.read_uris.clone();
        let uri = uri.to_owned();
        Box::pin(async move {
            uris.lock().unwrap().push(uri);
            Ok(json!({"contents": [{"uri": "mem://a", "text": "body"}]}))
        })
    }
}

fn config(scope: &str, id: &str) -> McpServerConfig {
    McpServerConfig {
        identifier: id.into(),
        name: format!("the {id} server"),
        transport: "stdio".into(),
        command: format!("{id}-server"),
        runtime_scope: if scope.is_empty() {
            "user".into()
        } else {
            scope.into()
        },
        ..Default::default()
    }
}

fn workspace_scope() -> String {
    normalize_runtime_scope("workspace:work")
}

type ScriptedRegistry = (
    Arc<Registry>,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<Value>>>,
    Arc<Mutex<Vec<String>>>,
);

fn scripted_registry() -> ScriptedRegistry {
    let tool_calls = Arc::new(Mutex::new(Vec::new()));
    let tool_args = Arc::new(Mutex::new(Vec::new()));
    let read_uris = Arc::new(Mutex::new(Vec::new()));
    let resources: Arc<Mutex<Vec<Value>>> =
        Arc::new(Mutex::new(vec![json!({"uri": "mem://a", "name": "a"})]));
    let connector = {
        let tool_calls = tool_calls.clone();
        let tool_args = tool_args.clone();
        let read_uris = read_uris.clone();
        Arc::new(move |_config: McpServerConfig| {
            let session = Scripted {
                tool_calls: tool_calls.clone(),
                tool_args: tool_args.clone(),
                resources: resources.clone(),
                read_uris: read_uris.clone(),
            };
            Box::pin(async move {
                Ok(Connected {
                    session: Box::new(session),
                    tools: vec![],
                })
            }) as BoxFuture<'static, Result<Connected, String>>
        })
    };
    (
        Arc::new(Registry::new(connector)),
        tool_calls,
        tool_args,
        read_uris,
    )
}

/// Go `executeLocalDelegatedTool`: `MCPRuntimeScope(workspaceHint)` is the
/// preferred scope, and the registry falls back to the user scope for
/// servers only the user configures.
#[tokio::test]
async fn resolve_scope_prefers_the_workspace_and_falls_back_to_user() {
    let (registry, ..) = scripted_registry();
    registry.replace_scope(&runtime_scope(""), vec![config("", "alpha")]);
    registry.replace_scope(&workspace_scope(), vec![config(&workspace_scope(), "beta")]);

    let runtime = RegistryMcpRuntime::new(registry, tokio::runtime::Handle::current());
    assert_eq!(
        runtime.resolve_scope("work", "alpha"),
        runtime_scope(""),
        "alpha lives only in the user scope, so the fallback wins"
    );
    assert_eq!(
        runtime.resolve_scope("work", "beta"),
        workspace_scope(),
        "beta is registered in the workspace scope"
    );
}

/// A tool call on a blocking thread — the worker loop's real posture —
/// auto-connects the server through the registry and passes the arguments
/// down to the session.
#[tokio::test]
async fn call_tool_from_a_blocking_thread_auto_connects_and_passes_through() {
    let (registry, tool_calls, tool_args, _) = scripted_registry();
    registry.replace_scope(&runtime_scope(""), vec![config("", "alpha")]);

    let reply = tokio::task::spawn_blocking(move || {
        let mut runtime = RegistryMcpRuntime::new(registry, tokio::runtime::Handle::current());
        let scope = runtime.resolve_scope("", "alpha");
        runtime.call_tool(&scope, "alpha", "search", &json!({"query": "rust"}))
    })
    .await
    .unwrap()
    .expect("the call succeeds");

    assert_eq!(reply["content"][0]["text"], "done");
    assert_eq!(
        tool_calls.lock().unwrap().as_slice(),
        &["search".to_string()]
    );
    assert_eq!(
        tool_args.lock().unwrap().as_slice(),
        &[json!({"query": "rust"})]
    );
}

/// Go marshals the resource list as a bare JSON array of the merged pages.
#[tokio::test]
async fn list_resources_marshals_the_merged_pages_as_an_array() {
    let (registry, ..) = scripted_registry();
    registry.replace_scope(&runtime_scope(""), vec![config("", "alpha")]);

    let result = tokio::task::spawn_blocking(move || {
        let mut runtime = RegistryMcpRuntime::new(registry, tokio::runtime::Handle::current());
        runtime.list_resources(&runtime_scope(""), "alpha")
    })
    .await
    .unwrap()
    .expect("the listing succeeds");
    let array = result.as_array().expect("a bare array like Go's marshal");
    assert_eq!(array.len(), 1);
    assert_eq!(array[0]["uri"], "mem://a");
}

/// The resource read passes the uri down to the session.
#[tokio::test]
async fn read_resource_passes_the_uri_through() {
    let (registry, _, _, read_uris) = scripted_registry();
    registry.replace_scope(&runtime_scope(""), vec![config("", "alpha")]);

    let result = tokio::task::spawn_blocking(move || {
        let mut runtime = RegistryMcpRuntime::new(registry, tokio::runtime::Handle::current());
        runtime.read_resource(&runtime_scope(""), "alpha", "mem://a")
    })
    .await
    .unwrap()
    .expect("the read succeeds");
    assert_eq!(result["contents"][0]["text"], "body");
    assert_eq!(
        read_uris.lock().unwrap().as_slice(),
        &["mem://a".to_string()]
    );
}
