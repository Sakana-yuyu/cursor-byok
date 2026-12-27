//! Standalone HTTP/MITM proxy debugger & live mirror log inspector
//! (replaces Go `cursor-proxy-debugger` + `cmd/cursor-proxy-debugger`).

#![forbid(unsafe_code)]

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::{
    Router,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use cursor_platform::certs::CertificateAuthority;
use cursor_platform::netproxy::Resolver;
use cursor_proxy::mirror::{MirrorPolicy, MirrorRecorder};
use cursor_proxy::{ProxyConfig, parse_backend_url, start_with_mirror};
use serde_json::json;
use tokio::net::TcpListener;

struct CaptureAllPolicy {
    hosts: Vec<String>,
}

impl MirrorPolicy for CaptureAllPolicy {
    fn enabled(&self) -> bool {
        true
    }

    fn hosts(&self) -> Vec<String> {
        self.hosts.clone()
    }
}

struct DebuggerState {
    mirror_raw_path: PathBuf,
    proxy_addr: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let web_addr: SocketAddr = std::env::var("DEBUGGER_WEB_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18099".to_string())
        .parse()?;
    let proxy_addr: SocketAddr = std::env::var("DEBUGGER_PROXY_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18098".to_string())
        .parse()?;
    let app_home = cursor_platform::appdata::AppPaths::from_env().root();
    let history_root = std::env::var("CURSOR_HISTORY_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| app_home.join("history"));

    let hosts: Vec<String> = std::env::var("DEBUGGER_MIRROR_HOSTS")
        .unwrap_or_else(|_| {
            "api2.cursor.sh,api3.cursor.sh,api.openai.com,api.anthropic.com,generativelanguage.googleapis.com".into()
        })
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let recorder = Arc::new(MirrorRecorder::new(
        &history_root,
        Arc::new(CaptureAllPolicy { hosts }),
    ));
    let mirror_raw_path = recorder.raw_log_path();

    let ca = Arc::new(CertificateAuthority::load_or_create(
        &app_home.join("ca.crt"),
        &app_home.join("ca.key"),
    )?);
    let backend_url = parse_backend_url("http://127.0.0.1:18090")?;
    let proxy_handle = start_with_mirror(
        proxy_addr,
        ProxyConfig {
            authority: ca,
            backend: backend_url,
            policy: Arc::new(|| false),
            resolver: Arc::new(Resolver::default()),
        },
        Some(recorder),
    )
    .await?;

    let state = Arc::new(DebuggerState {
        mirror_raw_path,
        proxy_addr: proxy_handle.address().to_string(),
    });
    let app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/records", get(list_records))
        .route("/", get(index_page))
        .with_state(state);

    let listener = TcpListener::bind(web_addr).await?;
    println!(
        "cursor-proxy-debugger listening on http://{web_addr} (MITM proxy http://{})",
        proxy_handle.address()
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    proxy_handle.stop().await;
    Ok(())
}

async fn index_page(State(state): State<Arc<DebuggerState>>) -> Response {
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Cursor Proxy Debugger</title></head><body><h1>Cursor Proxy Debugger (Rust)</h1><p>MITM Capture Proxy: <code>http://{}</code></p><p>Inspect captured records at <a href=\"/api/records\">/api/records</a>.</p></body></html>",
        state.proxy_addr
    );
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp
}

async fn list_records(State(state): State<Arc<DebuggerState>>) -> Response {
    let lines: Vec<serde_json::Value> = fs::read_to_string(&state.mirror_raw_path)
        .unwrap_or_default()
        .lines()
        .rev()
        .take(200)
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let body = serde_json::to_vec(&json!({
        "proxyAddr": state.proxy_addr,
        "path": state.mirror_raw_path.to_string_lossy(),
        "count": lines.len(),
        "records": lines,
    }))
    .unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}
