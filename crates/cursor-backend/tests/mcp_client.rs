//! The MCP wire client end to end: a stdio server the test process plays
//! itself, and axum servers for the two http transports.

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cursor_backend::mcp_client::connect_runtime;
use cursor_backend::mcp_scanner::McpServerConfig;
use serde_json::{Value, json};

/// When the harness re-runs this binary as the child, the env flag turns
/// the test into the server: one JSON-RPC line in, one answer line out.
/// Harness noise is never valid JSON, so the parent's reader ignores it.
#[test]
fn mcp_stdio_child() {
    if std::env::var("MCP_CHILD").is_err() {
        return;
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(_) => continue,
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = message.get("id").cloned();
        let result = match method {
            "initialize" => Some(json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "test-server", "version": "1"},
            })),
            "tools/list" => {
                if std::env::var("MCP_CHILD_LOOP_CURSOR").is_ok() {
                    // Every page points at the same next page: the repeated
                    // cursor guard must end the listing.
                    Some(json!({
                        "tools": [{"name": "loopy", "inputSchema": {"type": "object"}}],
                        "nextCursor": "forever",
                    }))
                } else if std::env::var("MCP_CHILD_BIG_SCHEMA").is_ok() {
                    let padding = "x".repeat(300 * 1024);
                    Some(json!({
                        "tools": [{"name": "fat", "inputSchema": {"type": "object", "description": padding}}],
                    }))
                } else {
                    Some(json!({
                        "tools": [{
                            "name": "search",
                            "description": "finds things",
                            "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
                        }],
                    }))
                }
            }
            "tools/call" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                Some(json!({
                    "content": [{"type": "text", "text": format!("called {params}")}],
                }))
            }
            "resources/list" => Some(json!({
                "resources": [{"uri": "file:///a", "name": "a"}],
            })),
            "resources/read" => Some(json!({
                "contents": [{"uri": "file:///a", "text": "the letter a"}],
            })),
            _ => None,
        };
        // Notifications carry no id and get no answer.
        let (Some(id), Some(result)) = (id, result) else {
            continue;
        };
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
        let mut out = stdout.lock();
        let _ = writeln!(out, "{}", serde_json::to_string(&answer).unwrap());
        let _ = out.flush();
    }
    std::process::exit(0);
}

fn stdio_config() -> McpServerConfig {
    let exe = std::env::current_exe().unwrap();
    McpServerConfig {
        identifier: "test".into(),
        name: "the test server".into(),
        transport: "stdio".into(),
        command: exe.to_string_lossy().to_string(),
        args: vec![
            "mcp_stdio_child".into(),
            "--exact".into(),
            "--nocapture".into(),
        ],
        env: [("MCP_CHILD".to_owned(), "1".to_owned())]
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn stdio_connect_handshakes_lists_and_calls() {
    let connected = connect_runtime(&stdio_config())
        .await
        .expect("the child server connects");
    assert_eq!(connected.tools.len(), 1, "the bounded listing ran");
    assert_eq!(connected.tools[0].tool_name, "search");
    assert_eq!(
        connected.tools[0].description.as_deref(),
        Some("finds things")
    );
    assert!(
        connected.tools[0].input_schema.is_some(),
        "the input schema converts to the proto value"
    );

    let mut session = connected.session;
    let answer = cursor_backend::mcp_registry::Session::call_tool(
        &mut *session,
        "search",
        &json!({"q": "rust"}),
    )
    .await
    .expect("the call round-trips");
    let text = answer["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("search"), "{text}");
    assert!(
        text.contains("rust"),
        "the arguments reached the server: {text}"
    );

    let (resources, next) =
        cursor_backend::mcp_registry::Session::list_resources(&mut *session, "")
            .await
            .unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["uri"], "file:///a");
    assert!(next.is_none());

    let read = cursor_backend::mcp_registry::Session::read_resource(&mut *session, "file:///a")
        .await
        .unwrap();
    assert_eq!(read["contents"][0]["text"], "the letter a");

    let close = cursor_backend::mcp_registry::Session::close(&mut *session).await;
    assert!(close.is_none(), "a clean shutdown: {close:?}");
}

#[tokio::test]
async fn a_repeated_tools_cursor_fails_the_connect() {
    let mut config = stdio_config();
    config
        .env
        .insert("MCP_CHILD_LOOP_CURSOR".into(), "1".into());
    let error = match connect_runtime(&config).await {
        Ok(_) => panic!("a looping cursor must not connect"),
        Err(error) => error,
    };
    assert!(error.contains("repeated cursor"), "{error}");
}

#[tokio::test]
async fn a_schema_over_the_byte_budget_fails_the_connect() {
    let mut config = stdio_config();
    config.env.insert("MCP_CHILD_BIG_SCHEMA".into(), "1".into());
    let error = match connect_runtime(&config).await {
        Ok(_) => panic!("an oversized schema must not connect"),
        Err(error) => error,
    };
    assert!(error.contains("schema limit"), "{error}");
}

#[tokio::test]
async fn a_missing_command_reports_the_operator_error() {
    let mut config = stdio_config();
    config.command = "definitely-not-a-real-mcp-server-binary".into();
    // The resolution error survives: it names the server and what to do.
    let error = match connect_runtime(&config).await {
        Ok(_) => panic!("the missing server must not connect"),
        Err(error) => error,
    };
    assert!(
        error.contains("definitely-not-a-real-mcp-server-binary") || error.contains("PATH"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// streamable-http
// ---------------------------------------------------------------------------

async fn http_axum_server(
    sse_mode: bool,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    use axum::body::Body;
    use axum::response::Response;
    use axum::{Router, routing::post};

    let posts = Arc::new(AtomicUsize::new(0));
    let counted = posts.clone();
    let app = Router::new().route(
        "/mcp",
        post(move |body: String| {
            let posts = counted.clone();
            async move {
                posts.fetch_add(1, Ordering::SeqCst);
                let message: Value = serde_json::from_str(&body).unwrap();
                let method = message["method"].as_str().unwrap_or("");
                if message.get("id").is_none() {
                    // A notification: accepted, no content.
                    return Response::builder().status(202).body(Body::empty()).unwrap();
                }
                let id = message["id"].clone();
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "serverInfo": {"name": "http-server", "version": "1"},
                    }),
                    "tools/list" => json!({
                        "tools": [{"name": "fetch", "inputSchema": {"type": "object"}}],
                    }),
                    "tools/call" => json!({"content": [{"type": "text", "text": "fetched"}]}),
                    _ => json!({}),
                };
                let answer = serde_json::to_string(&json!({
                    "jsonrpc": "2.0", "id": id, "result": result,
                }))
                .unwrap();
                let builder = Response::builder().header("mcp-session-id", "session-1");
                if sse_mode {
                    let frame = format!("data: {answer}\n\n");
                    builder
                        .header("content-type", "text/event-stream")
                        .body(Body::from(frame))
                        .unwrap()
                } else {
                    builder
                        .header("content-type", "application/json")
                        .body(Body::from(answer))
                        .unwrap()
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/mcp"), posts, server)
}

fn http_config(url: &str) -> McpServerConfig {
    McpServerConfig {
        identifier: "test".into(),
        name: "the http server".into(),
        transport: "streamable-http".into(),
        url: url.into(),
        headers: [("x-test-header".to_owned(), "yes".to_owned())]
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn streamable_http_json_mode_handshakes_lists_and_calls() {
    let (url, posts, server) = http_axum_server(false).await;
    let connected = connect_runtime(&http_config(&url))
        .await
        .expect("the http server connects");
    assert_eq!(connected.tools.len(), 1);
    assert_eq!(connected.tools[0].tool_name, "fetch");

    let mut session = connected.session;
    let answer =
        cursor_backend::mcp_registry::Session::call_tool(&mut *session, "fetch", &json!({}))
            .await
            .unwrap();
    assert_eq!(answer["content"][0]["text"], "fetched");
    assert!(
        posts.load(Ordering::SeqCst) >= 3,
        "initialize + list + call posted"
    );
    server.abort();
}

#[tokio::test]
async fn streamable_http_sse_mode_reads_the_response_off_the_stream() {
    let (url, _posts, server) = http_axum_server(true).await;
    let connected = connect_runtime(&http_config(&url))
        .await
        .expect("the sse-framed server connects");
    assert_eq!(connected.tools[0].tool_name, "fetch");
    let mut session = connected.session;
    let answer =
        cursor_backend::mcp_registry::Session::call_tool(&mut *session, "fetch", &json!({}))
            .await
            .unwrap();
    assert_eq!(answer["content"][0]["text"], "fetched");
    server.abort();
}

// ---------------------------------------------------------------------------
// legacy sse
// ---------------------------------------------------------------------------

async fn legacy_sse_server() -> (String, tokio::task::JoinHandle<()>) {
    use axum::body::Body;
    use axum::response::Response;
    use axum::{
        Router,
        routing::{get, post},
    };

    // POSTed requests arrive on this channel; the SSE stream answers them.
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let tx = Arc::new(tx);

    let post_tx = tx.clone();
    let poster = post(move |body: String| {
        let tx = post_tx.clone();
        async move {
            let message: Value = serde_json::from_str(&body).unwrap();
            let _ = tx.send(message);
            Response::builder().status(202).body(Body::empty()).unwrap()
        }
    });

    let rx = Arc::new(std::sync::Mutex::new(Some(rx)));
    let getter = get(move || {
        let rx = rx.clone();
        async move {
            let rx = rx.lock().unwrap().take().expect("one sse stream");
            let endpoint = futures_util::stream::once(async {
                Ok::<_, std::convert::Infallible>("event: endpoint\ndata: /messages\n\n".to_owned())
            });
            let answers = futures_util::stream::unfold(rx, |mut rx| async move {
                loop {
                    let message = rx.recv().await?;
                    if message.get("id").is_none() {
                        continue;
                    }
                    let method = message["method"].as_str().unwrap_or("").to_owned();
                    let id = message["id"].clone();
                    let result = match method.as_str() {
                        "initialize" => json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": {},
                            "serverInfo": {"name": "sse-server", "version": "1"},
                        }),
                        "tools/list" => json!({
                            "tools": [{"name": "legacy", "inputSchema": {"type": "object"}}],
                        }),
                        "tools/call" => {
                            json!({"content": [{"type": "text", "text": "legacy answer"}]})
                        }
                        _ => json!({}),
                    };
                    let answer = serde_json::to_string(&json!({
                        "jsonrpc": "2.0", "id": id, "result": result,
                    }))
                    .unwrap();
                    return Some((Ok(format!("event: message\ndata: {answer}\n\n")), rx));
                }
            });
            let stream = futures_util::StreamExt::chain(endpoint, answers);
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }
    });

    let app = Router::new()
        .route("/sse", getter)
        .route("/messages", poster);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/sse"), server)
}

#[tokio::test]
async fn legacy_sse_discovers_the_endpoint_and_round_trips() {
    let (url, server) = legacy_sse_server().await;
    let mut config = http_config(&url);
    config.transport = "sse".into();
    let connected = connect_runtime(&config)
        .await
        .expect("the legacy sse server connects");
    assert_eq!(connected.tools[0].tool_name, "legacy");
    let mut session = connected.session;
    let answer =
        cursor_backend::mcp_registry::Session::call_tool(&mut *session, "legacy", &json!({}))
            .await
            .unwrap();
    assert_eq!(answer["content"][0]["text"], "legacy answer");
    server.abort();
}
