//! The runtime registry's lifecycle and capability health, with the wire
//! scripted: what connects, what fails, and what the entries report.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::mcp_registry::{Connected, Registry, Session, status};
use cursor_backend::mcp_scanner::McpServerConfig;
use cursor_backend::supervisor_coordinator::BoxFuture;
use serde_json::Value;

#[derive(Default)]
struct Scripted {
    closes: Arc<Mutex<Vec<String>>>,
    tool_results: Arc<Mutex<Vec<Result<Value, String>>>>,
    tool_calls: Arc<Mutex<Vec<String>>>,
    pages: Arc<Mutex<Vec<cursor_backend::mcp_registry::ResourcePage>>>,
    close_error: Arc<Mutex<Option<String>>>,
    name: String,
}

impl Session for Scripted {
    fn close(&mut self) -> BoxFuture<'_, Option<String>> {
        let name = self.name.clone();
        let closes = self.closes.clone();
        let error = self.close_error.lock().unwrap().clone();
        Box::pin(async move {
            closes.lock().unwrap().push(name);
            error
        })
    }

    fn call_tool(&mut self, name: &str, _: &Value) -> BoxFuture<'_, Result<Value, String>> {
        let results = self.tool_results.clone();
        let calls = self.tool_calls.clone();
        let name = name.to_owned();
        Box::pin(async move {
            calls.lock().unwrap().push(name);
            if results.lock().unwrap().is_empty() {
                return Ok(serde_json::json!({"content": "fine"}));
            }
            results.lock().unwrap().remove(0)
        })
    }

    fn list_resources(
        &mut self,
        _: &str,
    ) -> BoxFuture<'_, Result<(Vec<Value>, Option<String>), String>> {
        let pages = self.pages.clone();
        Box::pin(async move {
            if pages.lock().unwrap().is_empty() {
                return Ok((vec![serde_json::json!({"uri": "a"})], None));
            }
            Ok(pages.lock().unwrap().remove(0))
        })
    }

    fn read_resource(&mut self, _: &str) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move { Ok(serde_json::json!({"contents": []})) })
    }
}

struct Connector {
    sessions: Mutex<Vec<Scripted>>,
    failures: Mutex<Vec<String>>,
    closes: Arc<Mutex<Vec<String>>>,
    tool_results: Arc<Mutex<Vec<Result<Value, String>>>>,
    tool_calls: Arc<Mutex<Vec<String>>>,
    pages: Arc<Mutex<Vec<cursor_backend::mcp_registry::ResourcePage>>>,
    close_error: Arc<Mutex<Option<String>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl Default for Connector {
    fn default() -> Self {
        Connector {
            sessions: Mutex::new(Vec::new()),
            failures: Mutex::new(Vec::new()),
            closes: Arc::new(Mutex::new(Vec::new())),
            tool_results: Arc::new(Mutex::new(Vec::new())),
            tool_calls: Arc::new(Mutex::new(Vec::new())),
            pages: Arc::new(Mutex::new(Vec::new())),
            close_error: Arc::new(Mutex::new(None)),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

fn registry() -> (Registry, Arc<Connector>) {
    let connector = Arc::new(Connector::default());
    let shared = connector.clone();
    let connect: cursor_backend::mcp_registry::Connector = Arc::new(move |config| {
        let connector = shared.clone();
        Box::pin(async move {
            connector
                .calls
                .lock()
                .unwrap()
                .push(config.identifier.clone());
            if !connector.failures.lock().unwrap().is_empty() {
                return Err(connector.failures.lock().unwrap().remove(0));
            }
            let scripted = connector.sessions.lock().unwrap().pop();
            let session = match scripted {
                Some(scripted) => scripted,
                None => Scripted {
                    closes: connector.closes.clone(),
                    tool_results: connector.tool_results.clone(),
                    tool_calls: connector.tool_calls.clone(),
                    pages: connector.pages.clone(),
                    close_error: connector.close_error.clone(),
                    name: config.identifier.clone(),
                },
            };
            Ok(Connected {
                session: Box::new(session),
                tools: vec![cursor_proto::agent::v1::McpToolDescriptor {
                    tool_name: "search".into(),
                    ..Default::default()
                }],
            })
        }) as BoxFuture<'static, Result<Connected, String>>
    });
    (Registry::new(connect), connector)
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

/// One spelling of the workspace scope for the whole test file: what the
/// normalizer makes of it is platform-dependent, so everything keys off
/// the same helper.
fn workspace_scope() -> String {
    cursor_backend::mcp_scanner::normalize_runtime_scope("workspace:work")
}

fn workspace_config(id: &str) -> McpServerConfig {
    config(&workspace_scope(), id)
}

#[tokio::test]
async fn replace_scope_registers_disconnected_entries_sorted_in_snapshot() {
    let (registry, _) = registry();
    registry.replace_scope(
        &workspace_scope(),
        vec![workspace_config("beta"), workspace_config("alpha")],
    );
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot.len(), 2);
    assert_eq!(snapshot[0].identifier, "alpha", "sorted by identifier");
    assert_eq!(snapshot[1].identifier, "beta");
    assert_eq!(snapshot[0].status, status::DISCONNECTED);
}

#[tokio::test]
async fn connect_connects_and_reports_the_tools() {
    let (registry, _) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].status, status::CONNECTED);
    assert_eq!(snapshot[0].capability_status, status::CONNECTED);
    assert_eq!(snapshot[0].tool_count, 1);
    assert!(snapshot[0].connected_at.is_some());
}

#[tokio::test]
async fn a_failed_connect_leaves_the_entry_in_error() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    connector
        .failures
        .lock()
        .unwrap()
        .push("the server exploded".into());
    let error = registry
        .connect(&workspace_scope(), "alpha")
        .await
        .unwrap_err();
    assert!(error.contains("the server exploded"));
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].status, status::ERROR);
    assert!(snapshot[0].last_error.contains("the server exploded"));
}

#[tokio::test]
async fn connect_unknown_server_is_an_error() {
    let (registry, _) = registry();
    let error = registry
        .connect(&workspace_scope(), "ghost")
        .await
        .unwrap_err();
    assert!(error.contains("not found"), "{error}");
}

#[tokio::test]
async fn replacing_the_scope_keeps_unchanged_entries_and_drops_removed() {
    let (registry, connector) = registry();
    registry.replace_scope(
        &workspace_scope(),
        vec![workspace_config("alpha"), workspace_config("beta")],
    );
    registry.connect(&workspace_scope(), "alpha").await.unwrap();

    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot.len(), 1, "beta is gone");
    assert_eq!(
        snapshot[0].status,
        status::CONNECTED,
        "alpha survived the sync"
    );

    // A changed configuration is a new server: the old session closes.
    let mut changed = workspace_config("alpha");
    changed.args = vec!["--different".into()];
    registry.replace_scope(&workspace_scope(), vec![changed]);
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].status, status::DISCONNECTED);
    // The stale session's close is detached on the runtime; give it a beat.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        connector
            .closes
            .lock()
            .unwrap()
            .iter()
            .any(|name| name == "alpha"),
        "the stale session closed: {:?}",
        connector.closes.lock().unwrap()
    );
}

#[tokio::test]
async fn disconnect_closes_the_session_and_clears_the_entry() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    registry
        .disconnect(&workspace_scope(), "alpha")
        .await
        .unwrap();
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].status, status::DISCONNECTED);
    assert_eq!(snapshot[0].tool_count, 0);
    assert!(snapshot[0].connected_at.is_none());
    // The detached close lands on the runtime; give it a beat.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        connector
            .closes
            .lock()
            .unwrap()
            .contains(&"alpha".to_owned()),
        "the session closed"
    );
}

#[tokio::test]
async fn a_failing_close_turns_the_disconnect_into_the_error_state() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    *connector.close_error.lock().unwrap() = Some("cannot close".into());
    let error = registry
        .disconnect(&workspace_scope(), "alpha")
        .await
        .unwrap_err();
    assert!(error.contains("cannot close"));
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].status, status::ERROR);
}

#[tokio::test]
async fn resolve_scope_falls_back_to_the_user_scope() {
    let (registry, _) = registry();
    registry.replace_scope("user", vec![config("user", "alpha")]);
    assert_eq!(
        registry.resolve_scope(&workspace_scope(), "alpha"),
        cursor_backend::mcp_scanner::runtime_scope(""),
        "the user scope answers when the workspace does not have the server"
    );
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    assert_eq!(
        registry.resolve_scope(&workspace_scope(), "alpha"),
        workspace_scope(),
        "the workspace wins when it has the server"
    );
}

#[tokio::test]
async fn call_tool_runs_and_health_counts_success() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    let result = registry
        .call_tool(
            &workspace_scope(),
            "alpha",
            "search",
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    assert_eq!(result["content"], "fine");
    assert_eq!(
        connector.tool_calls.lock().unwrap().clone(),
        vec!["search".to_owned()]
    );
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].capability_status, status::CONNECTED);
}

#[tokio::test]
async fn a_failing_tool_call_degrades_the_capability() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    connector
        .tool_results
        .lock()
        .unwrap()
        .push(Err("the tool broke".into()));
    let result = registry
        .call_tool(
            &workspace_scope(),
            "alpha",
            "search",
            &serde_json::json!({}),
        )
        .await;
    assert!(result.is_err());
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].capability_status, status::DEGRADED);
    assert!(snapshot[0].last_error.contains("the tool broke"));
}

#[tokio::test]
async fn an_error_flagged_result_is_a_health_failure_but_still_the_answer() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    connector.tool_results.lock().unwrap().push(Ok(
        serde_json::json!({"isError": true, "content": "bad input"}),
    ));
    let result = registry
        .call_tool(
            &workspace_scope(),
            "alpha",
            "search",
            &serde_json::json!({}),
        )
        .await
        .expect("the answer comes back even when flagged");
    assert_eq!(result["isError"], true);
    let snapshot = registry.snapshot(&workspace_scope());
    assert_eq!(snapshot[0].capability_status, status::DEGRADED);
}

#[tokio::test]
async fn calling_a_disconnected_server_is_an_error_without_a_connect() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    // A fresh entry tried connecting just now (the failure a moment ago):
    // inside the cooldown there is no lazy reconnect.
    connector.failures.lock().unwrap().push("down".into());
    let _ = registry.connect(&workspace_scope(), "alpha").await;
    let calls_before = connector.calls.lock().unwrap().len();
    let result = registry
        .call_tool(
            &workspace_scope(),
            "alpha",
            "search",
            &serde_json::json!({}),
        )
        .await;
    assert!(result.unwrap_err().contains("not connected"));
    assert_eq!(
        connector.calls.lock().unwrap().len(),
        calls_before,
        "no reconnect inside the cooldown"
    );
}

#[tokio::test]
async fn list_resources_follows_the_pages_until_the_cursor_runs_out() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    connector.pages.lock().unwrap().extend(vec![
        (vec![serde_json::json!({"uri": "a"})], Some("page-2".into())),
        (vec![serde_json::json!({"uri": "b"})], None),
    ]);
    let resources = registry
        .list_resources(&workspace_scope(), "alpha")
        .await
        .unwrap();
    assert_eq!(resources.len(), 2);
}

#[tokio::test]
async fn a_repeated_cursor_is_an_error_not_a_loop() {
    let (registry, connector) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    connector.pages.lock().unwrap().extend(vec![
        (vec![serde_json::json!({"uri": "a"})], Some("again".into())),
        (vec![serde_json::json!({"uri": "b"})], Some("again".into())),
    ]);
    let error = registry
        .list_resources(&workspace_scope(), "alpha")
        .await
        .unwrap_err();
    assert!(error.contains("repeated cursor"), "{error}");
}

#[tokio::test]
async fn descriptor_projects_only_connected_servers_with_tools() {
    let (registry, _) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    assert!(
        registry.descriptor(&workspace_scope(), "alpha").is_none(),
        "a disconnected server has no descriptor"
    );
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    let descriptor = registry
        .descriptor(&workspace_scope(), "alpha")
        .expect("a connected server projects");
    assert_eq!(descriptor.server_identifier, "alpha");
    assert_eq!(descriptor.server_name, "the alpha server");
    assert_eq!(descriptor.tools.len(), 1, "the discovered tools ride along");
    assert!(
        descriptor.server_use_instructions.is_some(),
        "the model hint fills the schema gap"
    );
}

#[tokio::test]
async fn close_disconnects_everything_and_reopens_empty() {
    let (registry, _) = registry();
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    registry.close();
    assert!(registry.snapshot(&workspace_scope()).is_empty());
    // And the registry works again afterwards.
    registry.replace_scope(&workspace_scope(), vec![workspace_config("alpha")]);
    registry.connect(&workspace_scope(), "alpha").await.unwrap();
    assert_eq!(
        registry.snapshot(&workspace_scope())[0].status,
        status::CONNECTED
    );
}
