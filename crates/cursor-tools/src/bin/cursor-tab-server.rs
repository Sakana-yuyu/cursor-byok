//! Standalone Cursor Tab completion server backed by `ConfigManager` + `RouterProviderLauncher`
//! (replaces Go `cursor-tab-server`).

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use cursor_backend::config::{ConfigManager, Store as ConfigStore};
use cursor_backend::model::types::{Message as ModelMessage, StreamRequest};
use cursor_backend::provider_launcher::RouterProviderLauncher;
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct TabServerState {
    configs: Arc<ConfigManager>,
    launcher: Arc<RouterProviderLauncher>,
}

fn json_resp(payload: Value) -> Response {
    let body = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listen: SocketAddr = std::env::var("TAB_SERVER_LISTEN_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18095".to_string())
        .parse()?;
    let home = cursor_platform::appdata::AppPaths::from_env().root();
    let configs = Arc::new(ConfigManager::new(ConfigStore::new(
        home.join("config.yaml"),
    ))?);
    let launcher = Arc::new(RouterProviderLauncher::new(Arc::clone(&configs))?);
    let state = Arc::new(TabServerState { configs, launcher });

    let app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/aiserver.v1.AiService/StreamCpp", post(handle_stream_cpp))
        .route(
            "/aiserver.v1.AiService/CppConfig",
            post(|| async {
                json_resp(json!({
                    "aboveRadius": 20,
                    "belowRadius": 20,
                    "isOn": true,
                }))
            }),
        )
        .route(
            "/aiserver.v1.CppService/AvailableModels",
            post(|State(s): State<Arc<TabServerState>>| async move {
                let names: Vec<String> = s
                    .configs
                    .current()
                    .model_adapters
                    .into_iter()
                    .filter(|a| !a.disabled)
                    .map(|a| a.id)
                    .collect();
                json_resp(
                    json!({ "models": if names.is_empty() { vec!["fast".into()] } else { names } }),
                )
            }),
        )
        .route(
            "/aiserver.v1.FileSyncService/FSIsEnabledForUser",
            post(|| async { json_resp(json!({ "enabled": true })) }),
        )
        .route(
            "/aiserver.v1.FileSyncService/FSConfig",
            post(|| async { json_resp(json!({ "checkFilesyncHashPercent": 0.0 })) }),
        )
        .route(
            "/aiserver.v1.AiService/{*procedure}",
            post(|| async { json_resp(json!({})) }),
        )
        .route(
            "/aiserver.v1.CppService/{*procedure}",
            post(|| async { json_resp(json!({})) }),
        )
        .route(
            "/aiserver.v1.FileSyncService/{*procedure}",
            post(|| async { json_resp(json!({})) }),
        )
        .with_state(state);

    let listener = TcpListener::bind(listen).await?;
    println!("cursor-tab-server listening on http://{listen}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

async fn handle_stream_cpp(State(state): State<Arc<TabServerState>>, req: Request) -> Response {
    let bytes = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let prefix = payload
        .get("currentFile")
        .and_then(|f| f.get("contents"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model_id = state
        .configs
        .current()
        .model_adapters
        .into_iter()
        .find(|a| !a.disabled)
        .map(|a| a.id)
        .unwrap_or_default();

    if model_id.is_empty() || prefix.trim().is_empty() {
        return json_resp(json!({ "text": "", "doneEdit": true }));
    }

    let stream_req = StreamRequest {
        model_call_id: "tab-cpp".into(),
        model_id,
        max_tokens: 256,
        messages: vec![
            ModelMessage {
                role: "system".into(),
                content: "Complete the code concisely. Return only the completion text.".into(),
                ..Default::default()
            },
            ModelMessage {
                role: "user".into(),
                content: prefix.to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    match state.launcher.stream_oneshot(&stream_req).await {
        Ok(text) => json_resp(json!({ "text": text, "doneEdit": true })),
        Err(_) => json_resp(json!({ "text": "", "doneEdit": true })),
    }
}
