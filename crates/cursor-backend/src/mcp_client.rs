//! The wire end of the MCP runtime: a JSON-RPC client speaking the MCP
//! protocol over stdio, streamable-http, or the legacy sse transport, and
//! the connector the registry uses to turn a server configuration into a
//! connected session with its discovered tools.
//!
//! Go's reference implementation is the modelcontextprotocol go-sdk; what
//! is ported here is exactly the surface `connectMCPRuntime` uses: the
//! initialize handshake, `tools/list` (bounded), `tools/call`,
//! `resources/list`, `resources/read`, and the transport concerns — the
//! stderr tail in start-up errors, the hidden window, the terminate grace
//! on close, per-request header injection, and the session-id header of
//! the streamable-http transport.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::mcp_registry::{Connected, Connector, Session};
use crate::mcp_runtime::StderrBuffer;
use crate::mcp_scanner::McpServerConfig;
use crate::model::go_json;
use crate::supervisor_coordinator::BoxFuture;

/// The protocol revision the handshake offers. Streamable-http exists
/// since 2025-03-26; servers answer with the revision they picked, which
/// the session accepts as long as the base methods work.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Go `mcpMaxDiscoveredTools`: a server advertising more tools is broken.
pub const MAX_DISCOVERED_TOOLS: usize = 128;
/// Go `mcpMaxSchemaBytes`: the total input-schema bytes one server may cost.
pub const MAX_SCHEMA_BYTES: usize = 256 << 10;
/// Go `mcpProcessCloseDuration`: stdin closes, the server gets this long to
/// leave, then it is killed.
pub const PROCESS_CLOSE_DURATION: Duration = Duration::from_secs(2);

/// A request's response, or the transport/protocol failure.
type Pending = oneshot::Sender<Result<Value, String>>;

/// One transport's way of getting a response to a request.
trait Transport: Send + Sync {
    /// Sends a request and waits for its response.
    fn call(&self, id: u64, method: &str, params: Value) -> BoxFuture<'_, Result<Value, String>>;
    /// Sends a notification; delivery failures are dropped on the floor,
    /// the way Go's sdk treats notification writes.
    fn notify(&self, method: &str, params: Value) -> BoxFuture<'_, ()>;
    /// Ends the transport; an error message when the shutdown itself
    /// failed, for the registry to record.
    fn close(&self) -> BoxFuture<'_, Option<String>>;
}

/// The MCP client: id allocation, the handshake, and the methods the
/// registry's sessions are made of.
pub struct Client {
    transport: Box<dyn Transport>,
    next_id: AtomicU64,
}

impl Client {
    /// Connects the transport and runs the initialize handshake.
    async fn connect(transport: Box<dyn Transport>) -> Result<Self, String> {
        let client = Client {
            transport,
            next_id: AtomicU64::new(1),
        };
        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "cursor-byok", "version": "dev"},
                }),
            )
            .await?;
        client
            .transport
            .notify("notifications/initialized", json!({}))
            .await;
        Ok(client)
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.transport.call(id, method, params).await
    }
}

impl Session for Client {
    fn close(&mut self) -> BoxFuture<'_, Option<String>> {
        self.transport.close()
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> BoxFuture<'_, Result<Value, String>> {
        let params = json!({
            "name": name,
            "arguments": arguments.clone(),
        });
        Box::pin(async move { self.request("tools/call", params).await })
    }

    fn list_resources(
        &mut self,
        cursor: &str,
    ) -> BoxFuture<'_, Result<crate::mcp_registry::ResourcePage, String>> {
        let params = if cursor.is_empty() {
            json!({})
        } else {
            json!({"cursor": cursor})
        };
        Box::pin(async move {
            let result = self.request("resources/list", params).await?;
            let resources = result
                .get("resources")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let next = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            Ok((resources, next))
        })
    }

    fn read_resource(&mut self, uri: &str) -> BoxFuture<'_, Result<Value, String>> {
        let params = json!({"uri": uri});
        Box::pin(async move { self.request("resources/read", params).await })
    }
}

/// Parses one JSON-RPC response message: the result, the error, or a
/// protocol complaint.
fn response_payload(message: Value) -> Result<Value, String> {
    if let Some(error) = message.get("error") {
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown json-rpc error");
        return Err(text.to_owned());
    }
    match message.get("result") {
        Some(result) => Ok(result.clone()),
        None => Err("json-rpc response carries neither result nor error".into()),
    }
}

// ---------------------------------------------------------------------------
// stdio
// ---------------------------------------------------------------------------

/// The stdio transport: newline-delimited JSON-RPC over the child's pipes,
/// stderr spooling into the tail buffer, responses dispatched to their
/// waiters by id.
struct StdioTransport {
    stdin: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
    child: tokio::sync::Mutex<Option<tokio::process::Child>>,
}

impl StdioTransport {
    /// Spawns the server and starts the reader tasks. The stderr buffer is
    /// shared with the caller so a failed handshake can quote the tail.
    async fn spawn(
        resolved: &str,
        args: &[String],
        env: Vec<String>,
        cwd: &str,
        stderr: Arc<Mutex<StderrBuffer>>,
    ) -> Result<Self, String> {
        let mut command = tokio::process::Command::new(resolved);
        command
            .args(args)
            .env_clear()
            .envs(env.iter().filter_map(|entry| {
                entry
                    .split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
            }))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if !cwd.trim().is_empty() {
            command.current_dir(cwd.trim());
        }
        #[cfg(windows)]
        {
            // Go `hiddenWindowAttr`: the server is invisible.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("start mcp stdio server: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "mcp stdio server stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "mcp stdio server stdout unavailable".to_owned())?;
        let stderr_pipe = child.stderr.take();

        let pending: Arc<Mutex<HashMap<u64, Pending>>> = Arc::new(Mutex::new(HashMap::new()));

        // Stdout reader: newline-delimited responses to their waiters.
        {
            let pending = pending.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let message: Value = match serde_json::from_str(&line) {
                        Ok(message) => message,
                        Err(_) => continue,
                    };
                    // Server requests and notifications carry no response
                    // expectation of ours; only responses are dispatched.
                    let Some(id) = message.get("id").and_then(Value::as_u64) else {
                        continue;
                    };
                    if let Some(waiter) = pending.lock().unwrap().remove(&id) {
                        let _ = waiter.send(response_payload(message));
                    }
                }
                // The pipe closed: every waiter hears the server died.
                for (_, waiter) in pending.lock().unwrap().drain() {
                    let _ = waiter.send(Err("mcp stdio server closed its output".into()));
                }
            });
        }

        // Stderr spooler.
        if let Some(stderr_pipe) = stderr_pipe {
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, BufReader};
                let mut reader = BufReader::new(stderr_pipe);
                let mut chunk = [0u8; 4096];
                while let Ok(count) = reader.read(&mut chunk).await {
                    if count == 0 {
                        break;
                    }
                    stderr.lock().unwrap().write(&chunk[..count]);
                }
            });
        }

        Ok(StdioTransport {
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            pending,
            child: tokio::sync::Mutex::new(Some(child)),
        })
    }

    async fn write_message(&self, message: &Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let mut line = go_json::encode(message);
        line.push('\n');
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| "mcp stdio server stdin is closed".to_owned())?;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("write to mcp stdio server: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("flush mcp stdio server stdin: {error}"))
    }
}

impl Transport for StdioTransport {
    fn call(&self, id: u64, method: &str, params: Value) -> BoxFuture<'_, Result<Value, String>> {
        let method = method.to_owned();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().insert(id, tx);
            let message = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            });
            if let Err(error) = self.write_message(&message).await {
                self.pending.lock().unwrap().remove(&id);
                return Err(error);
            }
            match rx.await {
                Ok(result) => result,
                Err(_) => Err("mcp stdio server closed its output".into()),
            }
        })
    }

    fn notify(&self, method: &str, params: Value) -> BoxFuture<'_, ()> {
        let message = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        Box::pin(async move {
            let _ = self.write_message(&message).await;
        })
    }

    fn close(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            // Closing stdin is the protocol's goodbye; the server gets the
            // terminate grace, then it is killed.
            let _stdin = self.stdin.lock().await.take();
            drop(_stdin);
            let mut guard = self.child.lock().await;
            let mut child = guard.take()?;
            match tokio::time::timeout(PROCESS_CLOSE_DURATION, child.wait()).await {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(format!("wait for mcp stdio server: {error}")),
                Err(_) => match child.kill().await {
                    Ok(()) => None,
                    Err(error) => Some(format!("kill mcp stdio server: {error}")),
                },
            }
        })
    }
}

// ---------------------------------------------------------------------------
// streamable-http
// ---------------------------------------------------------------------------

/// The streamable-http transport: every message is a POST; the answer is
/// either one JSON document or an SSE stream the response arrives on. The
/// session id the server assigns at initialize rides every later POST.
struct HttpTransport {
    client: reqwest::Client,
    endpoint: String,
    headers: HashMap<String, String>,
    session_id: Mutex<Option<String>>,
}

impl HttpTransport {
    fn connect(endpoint: &str, headers: HashMap<String, String>) -> Result<Self, String> {
        // Same as model::send: the first installer wins.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            // No client-wide timeout: streams stay open. The registry's
            // operation timeout bounds every call from the outside.
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("build mcp http client: {error}"))?;
        Ok(HttpTransport {
            client,
            endpoint: endpoint.trim().to_owned(),
            headers,
            session_id: Mutex::new(None),
        })
    }

    fn decorate(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        for (key, value) in &self.headers {
            request = request.header(key, value);
        }
        if let Some(session) = self.session_id.lock().unwrap().clone() {
            request = request.header("mcp-session-id", session);
        }
        request
    }

    /// Reads an SSE response body for the frame answering `id`. Notifications
    /// and unrelated frames are dropped, the way a single-operation POST
    /// stream is specified to be consumed.
    async fn read_sse_response(response: reqwest::Response, id: u64) -> Result<Value, String> {
        let mut data = String::new();
        let mut stream = response.bytes_stream();
        loop {
            let chunk = match futures_util::StreamExt::next(&mut stream).await {
                Some(Ok(chunk)) => chunk,
                Some(Err(error)) => return Err(format!("read mcp sse stream: {error}")),
                None => return Err("mcp sse stream ended without the response".into()),
            };
            data.push_str(&String::from_utf8_lossy(&chunk));
            // SSE frames are separated by a blank line.
            while let Some(end) = data.find("\n\n").or_else(|| data.find("\r\n\r\n")) {
                let frame: String = data.drain(..end).collect();
                data = data.trim_start_matches(['\r', '\n']).to_string();
                let payload: String = frame
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:").map(str::trim))
                    .collect::<Vec<_>>()
                    .join("\n");
                if payload.is_empty() {
                    continue;
                }
                let message: Value = match serde_json::from_str(&payload) {
                    Ok(message) => message,
                    Err(_) => continue,
                };
                if message.get("id").and_then(Value::as_u64) == Some(id) {
                    return response_payload(message);
                }
            }
        }
    }

    async fn post(&self, message: Value, id: Option<u64>) -> Result<Value, String> {
        let response = self
            .decorate(
                self.client
                    .post(&self.endpoint)
                    .body(go_json::encode(&message)),
            )
            .send()
            .await
            .map_err(|error| format!("post to mcp server: {error}"))?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            *self.session_id.lock().unwrap() = Some(session.to_owned());
        }
        if !response.status().is_success() {
            return Err(format!("mcp server answered http {}", response.status()));
        }
        // Notifications expect no payload at all.
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if content_type.contains("text/event-stream") {
            return Self::read_sse_response(response, id).await;
        }
        let text = response
            .text()
            .await
            .map_err(|error| format!("read mcp response: {error}"))?;
        if text.trim().is_empty() {
            return Err("mcp server answered with an empty body".into());
        }
        let message: Value =
            serde_json::from_str(&text).map_err(|error| format!("decode mcp response: {error}"))?;
        response_payload(message)
    }
}

impl Transport for HttpTransport {
    fn call(&self, id: u64, method: &str, params: Value) -> BoxFuture<'_, Result<Value, String>> {
        let method = method.to_owned();
        Box::pin(async move {
            let message = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            });
            self.post(message, Some(id)).await
        })
    }

    fn notify(&self, method: &str, params: Value) -> BoxFuture<'_, ()> {
        let method = method.to_owned();
        Box::pin(async move {
            let message = json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            });
            let _ = self.post(message, None).await;
        })
    }

    fn close(&self) -> BoxFuture<'_, Option<String>> {
        // The spec's goodbye is a DELETE with the session id; a server that
        // does not implement it answers 405, which is not an error.
        Box::pin(async move {
            if self.session_id.lock().unwrap().is_none() {
                return None;
            }
            let result = self
                .decorate(self.client.delete(&self.endpoint))
                .send()
                .await;
            match result {
                Ok(_) => None,
                Err(error) => Some(format!("close mcp http session: {error}")),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// legacy sse
// ---------------------------------------------------------------------------

/// The legacy sse transport: a long-lived GET stream carries an `endpoint`
/// event naming the POST url; requests POSTed there are answered by
/// `message` events on the stream.
struct SseTransport {
    client: reqwest::Client,
    post_url: String,
    headers: HashMap<String, String>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
}

impl SseTransport {
    async fn connect(endpoint: &str, headers: HashMap<String, String>) -> Result<Self, String> {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("build mcp sse client: {error}"))?;
        let mut request = client.get(endpoint).header("accept", "text/event-stream");
        for (key, value) in &headers {
            request = request.header(key, value);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("open mcp sse stream: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "mcp sse stream answered http {}",
                response.status()
            ));
        }

        let pending: Arc<Mutex<HashMap<u64, Pending>>> = Arc::new(Mutex::new(HashMap::new()));
        let (endpoint_tx, endpoint_rx) = oneshot::channel::<String>();
        {
            let pending = pending.clone();
            let mut endpoint_tx = Some(endpoint_tx);
            tokio::spawn(async move {
                let mut stream = response.bytes_stream();
                let mut data = String::new();
                loop {
                    let chunk = match futures_util::StreamExt::next(&mut stream).await {
                        Some(Ok(chunk)) => chunk,
                        _ => break,
                    };
                    data.push_str(&String::from_utf8_lossy(&chunk));
                    while let Some(end) = data.find("\n\n").or_else(|| data.find("\r\n\r\n")) {
                        let frame: String = data.drain(..end).collect();
                        data = data.trim_start_matches(['\r', '\n']).to_string();
                        let mut event = "message";
                        let mut payload = String::new();
                        for line in frame.lines() {
                            if let Some(name) = line.strip_prefix("event:") {
                                event = name.trim();
                            } else if let Some(value) = line.strip_prefix("data:") {
                                if !payload.is_empty() {
                                    payload.push('\n');
                                }
                                payload.push_str(value.trim());
                            }
                        }
                        if event == "endpoint" {
                            if let Some(tx) = endpoint_tx.take() {
                                let _ = tx.send(payload.clone());
                            }
                            continue;
                        }
                        let message: Value = match serde_json::from_str(&payload) {
                            Ok(message) => message,
                            Err(_) => continue,
                        };
                        if let Some(id) = message.get("id").and_then(Value::as_u64)
                            && let Some(waiter) = pending.lock().unwrap().remove(&id)
                        {
                            let _ = waiter.send(response_payload(message));
                        }
                    }
                }
                for (_, waiter) in pending.lock().unwrap().drain() {
                    let _ = waiter.send(Err("mcp sse stream closed".into()));
                }
            });
        }

        let raw = endpoint_rx
            .await
            .map_err(|_| "mcp sse stream closed before the endpoint event".to_owned())?;
        // The endpoint event is relative to the stream url.
        let base = url::Url::parse(endpoint.trim())
            .map_err(|error| format!("parse mcp sse endpoint: {error}"))?;
        let post_url = base
            .join(raw.trim())
            .map_err(|error| format!("resolve mcp sse post url: {error}"))?
            .to_string();
        Ok(SseTransport {
            client,
            post_url,
            headers,
            pending,
        })
    }
}

impl Transport for SseTransport {
    fn call(&self, id: u64, method: &str, params: Value) -> BoxFuture<'_, Result<Value, String>> {
        let method = method.to_owned();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().insert(id, tx);
            let message = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            });
            let mut request = self
                .client
                .post(&self.post_url)
                .header("content-type", "application/json")
                .body(go_json::encode(&message));
            for (key, value) in &self.headers {
                request = request.header(key, value);
            }
            if let Err(error) = request.send().await {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("post to mcp sse server: {error}"));
            }
            match rx.await {
                Ok(result) => result,
                Err(_) => Err("mcp sse stream closed".into()),
            }
        })
    }

    fn notify(&self, method: &str, params: Value) -> BoxFuture<'_, ()> {
        let method = method.to_owned();
        Box::pin(async move {
            let message = json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            });
            let mut request = self
                .client
                .post(&self.post_url)
                .header("content-type", "application/json")
                .body(go_json::encode(&message));
            for (key, value) in &self.headers {
                request = request.header(key, value);
            }
            let _ = request.send().await;
        })
    }

    fn close(&self) -> BoxFuture<'_, Option<String>> {
        // Dropping the transport drops the response bodies and ends the
        // stream; there is no protocol goodbye here.
        Box::pin(async move { None })
    }
}

// ---------------------------------------------------------------------------
// the connector
// ---------------------------------------------------------------------------

/// Go `mcpToolDescriptor`: a server's tool as the proto descriptor, or
/// nothing for a nameless entry.
fn tool_descriptor(tool: &Value) -> Option<cursor_proto::agent::v1::McpToolDescriptor> {
    let name = tool.get("name").and_then(Value::as_str)?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let mut descriptor = cursor_proto::agent::v1::McpToolDescriptor {
        tool_name: name,
        ..Default::default()
    };
    if let Some(description) = tool
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        descriptor.description = Some(description.to_owned());
    }
    if let Some(schema) = tool.get("inputSchema").filter(|schema| !schema.is_null()) {
        descriptor.input_schema = Some(crate::started_tool_call::struct_value(schema));
    }
    Some(descriptor)
}

/// Go `listBoundedMCPTools`: the paginated listing with the tool-count and
/// schema-byte budgets, and the repeated-cursor guard.
async fn list_bounded_tools(
    client: &Client,
    server_name: &str,
) -> Result<Vec<cursor_proto::agent::v1::McpToolDescriptor>, String> {
    let mut output = Vec::new();
    let mut cursor = String::new();
    let mut seen = std::collections::HashSet::new();
    let mut schema_bytes = 0usize;
    loop {
        let params = if cursor.is_empty() {
            json!({})
        } else {
            json!({"cursor": cursor})
        };
        let result = client
            .request("tools/list", params)
            .await
            .map_err(|error| format!("list mcp tools for {server_name:?}: {error}"))?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for tool in &tools {
            if output.len() >= MAX_DISCOVERED_TOOLS {
                return Err(format!(
                    "mcp server {server_name:?} exceeds the {MAX_DISCOVERED_TOOLS} tool limit"
                ));
            }
            if let Some(schema) = tool.get("inputSchema").filter(|schema| !schema.is_null()) {
                schema_bytes += go_json::encode(schema).len();
                if schema_bytes > MAX_SCHEMA_BYTES {
                    return Err(format!(
                        "mcp server {server_name:?} exceeds the {MAX_SCHEMA_BYTES} byte schema limit"
                    ));
                }
            }
            if let Some(descriptor) = tool_descriptor(tool) {
                output.push(descriptor);
            }
        }
        let next = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if next.is_empty() {
            return Ok(output);
        }
        if !seen.insert(next.clone()) {
            return Err(format!(
                "list mcp tools for {server_name:?} returned a repeated cursor"
            ));
        }
        cursor = next;
    }
}

/// Go `connectMCPRuntime`: pick the transport, run the handshake, list the
/// tools; any failure closes what was opened and quotes the stderr tail.
pub async fn connect_runtime(config: &McpServerConfig) -> Result<Connected, String> {
    let transport_kind = config.transport.trim().to_lowercase();
    let transport_kind = if transport_kind.is_empty() {
        "stdio".to_owned()
    } else {
        transport_kind
    };

    let (transport, stderr): (Box<dyn Transport>, Option<Arc<Mutex<StderrBuffer>>>) =
        match transport_kind.as_str() {
            "stdio" => {
                if config.command.trim().is_empty() {
                    return Err(format!("mcp stdio server {:?} has no command", config.name));
                }
                let resolved = crate::mcp_runtime::resolve_stdio_command(config)?;
                let stderr = Arc::new(Mutex::new(StderrBuffer::new(
                    crate::mcp_runtime::STDERR_TAIL_LIMIT,
                )));
                let mut env: Vec<String> = std::env::vars()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect();
                for (key, value) in &config.env {
                    env.push(format!("{key}={value}"));
                }
                let transport = StdioTransport::spawn(
                    &resolved,
                    &config.args,
                    env,
                    &config.cwd,
                    stderr.clone(),
                )
                .await
                .map_err(|error| format!("{error}{}", stderr.lock().unwrap().suffix()))?;
                (Box::new(transport), Some(stderr))
            }
            "http" | "streamable-http" | "streamable_http" => {
                if config.url.trim().is_empty() {
                    return Err(format!("mcp http server {:?} has no url", config.name));
                }
                (
                    Box::new(HttpTransport::connect(
                        &config.url,
                        config.headers.clone().into_iter().collect(),
                    )?),
                    None,
                )
            }
            "sse" => {
                if config.url.trim().is_empty() {
                    return Err(format!("mcp sse server {:?} has no url", config.name));
                }
                (
                    Box::new(
                        SseTransport::connect(
                            &config.url,
                            config.headers.clone().into_iter().collect(),
                        )
                        .await?,
                    ),
                    None,
                )
            }
            other => return Err(format!("unsupported mcp transport {other:?}")),
        };

    let suffix = move || {
        stderr
            .as_ref()
            .map(|buffer| buffer.lock().unwrap().suffix())
            .unwrap_or_default()
    };

    let client = match Client::connect(transport).await {
        Ok(client) => client,
        Err(error) => {
            return Err(format!(
                "connect mcp server {:?}: {error}{}",
                config.name,
                suffix()
            ));
        }
    };
    let tools = match list_bounded_tools(&client, &config.name).await {
        Ok(tools) => tools,
        Err(error) => {
            let mut client = client;
            let _ = Session::close(&mut client).await;
            return Err(format!("{error}{}", suffix()));
        }
    };
    Ok(Connected {
        session: Box::new(client),
        tools,
    })
}

/// The production connector the service layer hands to `Registry::new`.
pub fn connector() -> Connector {
    Arc::new(|config| Box::pin(async move { connect_runtime(&config).await }))
}
