//! Compat mock responses and upstream forwarding (Go `internal/backend/server/upstream`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use prost::Message as _;
use prost_reflect::DynamicMessage;
use serde_json::{Value, json};

use crate::config::ConfigManager;

/// Stable path encryption key required by cursor-agent CLI for repo identity.
pub const LOCAL_PATH_ENCRYPTION_KEY: &str =
    "6f6e63652d6c6f63616c2d706174682d656e6372797074696f6e2d6b6579";

/// Optional provider for Cursor control-plane authorization headers.
pub trait ControlPlaneAuth: Send + Sync + 'static {
    fn signed_in(&self) -> bool;
    fn authorization_header(&self) -> Result<String, String>;
}

/// No-op control-plane auth used when no Cursor account is signed in.
#[derive(Default)]
pub struct NoControlPlaneAuth;

impl ControlPlaneAuth for NoControlPlaneAuth {
    fn signed_in(&self) -> bool {
        false
    }

    fn authorization_header(&self) -> Result<String, String> {
        Err("Cursor account is not signed in".into())
    }
}

/// Builds a Connect-compatible JSON or binary protobuf unary response matching
/// the incoming request's `Content-Type` (`application/proto`, `application/connect+proto`,
/// or `application/json`), mirroring Go's `upstream.MockProtoAction`.
pub fn connect_proto_response(
    req_headers: &HeaderMap,
    status: StatusCode,
    proto_type: &str,
    payload: Value,
) -> Response {
    let ct = req_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    if (ct == "application/proto" || ct == "application/connect+proto")
        && let Some(desc) = cursor_proto::DESCRIPTORS.get_message_by_name(proto_type)
    {
        let opts = prost_reflect::DeserializeOptions::new().deny_unknown_fields(false);
        let encoded = serde_json::to_string(&payload)
            .ok()
            .and_then(|s| {
                let mut de = serde_json::Deserializer::from_str(&s);
                DynamicMessage::deserialize_with_options(desc.clone(), &mut de, &opts).ok()
            })
            .map(|msg| msg.encode_to_vec())
            .unwrap_or_default();

        if ct == "application/connect+proto" {
            let mut framed = Vec::with_capacity(5 + encoded.len() + 7);
            framed.push(0u8);
            framed.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
            framed.extend_from_slice(&encoded);
            // End-of-stream empty JSON frame `{}`
            framed.push(crate::connect::END_STREAM);
            framed.extend_from_slice(&2u32.to_be_bytes());
            framed.extend_from_slice(b"{}");
            let mut resp = Response::new(Body::from(framed));
            *resp.status_mut() = status;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/connect+proto"),
            );
            return resp;
        }

        let mut resp = Response::new(Body::from(encoded));
        *resp.status_mut() = status;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/proto"),
        );
        return resp;
    }

    connect_json_response(status, payload)
}

/// Builds a Connect-compatible JSON unary response.
pub fn connect_json_response(status: StatusCode, payload: Value) -> Response {
    let body = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

pub fn server_time_payload() -> Value {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    json!({
        "serverTime": now_ms.to_string(),
        "serverTimeMs": now_ms,
    })
}

pub fn server_config_payload() -> Value {
    json!({
        "bugConfigResponse": {
            "linterStrategyV1": { "enabled": false }
        },
        "isDevDoNotUseForSecretThingsBecauseCanBeSpoofedByUsers": false,
        "indexingConfig": {
            "maxConcurrentUploads": 16,
            "absoluteMaxNumberFiles": 50000,
            "defaultUserPathEncryptionKey": LOCAL_PATH_ENCRYPTION_KEY,
            "defaultTeamPathEncryptionKey": LOCAL_PATH_ENCRYPTION_KEY,
        },
        "clientTracingConfig": {
            "globalSampleRate": 0.0,
            "tracesSampleRate": 0.0,
        },
        "chatConfig": {
            "disableUnification": false,
        },
    })
}

pub fn available_models_payload(configs: &ConfigManager) -> Value {
    let cfg = configs.current();
    let models: Vec<Value> = cfg
        .model_adapters
        .iter()
        .filter(|a| !a.disabled)
        .map(|a| {
            let name = if a.display_name.trim().is_empty() {
                a.model_id.trim()
            } else {
                a.display_name.trim()
            };
            json!({
                "name": name,
                "defaultOn": true,
                "isLongContextOnly": false,
                "isChatOnly": false,
                "supportsAgent": true,
                "supportsThinking": !a.reasoning_effort.trim().is_empty(),
                "supportsImages": true,
                "supportsNonMaxMode": true,
                "contextWindow": a.context_window_tokens,
                "tooltipData": {
                    "markdownContent": a.tooltip_data,
                },
            })
        })
        .collect();
    let model_names: Vec<String> = models
        .iter()
        .filter_map(|m| m.get("name").and_then(Value::as_str).map(String::from))
        .collect();
    json!({
        "models": models,
        "modelNames": model_names,
    })
}

pub fn usable_models_payload(configs: &ConfigManager) -> Value {
    let cfg = configs.current();
    let models: Vec<Value> = cfg
        .model_adapters
        .iter()
        .filter(|a| !a.disabled)
        .map(|a| {
            let id = if a.id.trim().is_empty() {
                a.model_id.trim()
            } else {
                a.id.trim()
            };
            let display = if a.display_name.trim().is_empty() {
                a.model_id.trim()
            } else {
                a.display_name.trim()
            };
            json!({
                "modelId": id,
                "displayModelId": id,
                "displayName": display,
                "displayNameShort": display,
                "aliases": [a.model_id.trim()],
                "supportsThinking": !a.reasoning_effort.trim().is_empty(),
                "supportsImages": true,
                "supportsAgent": true,
                "maxMode": true,
                "contextWindowTokens": a.context_window_tokens,
            })
        })
        .collect();
    json!({ "models": models })
}

pub fn default_model_payload(configs: &ConfigManager) -> Value {
    let cfg = configs.current();
    let first = cfg
        .model_adapters
        .iter()
        .find(|a| !a.disabled)
        .map(|a| {
            if !a.display_name.trim().is_empty() {
                a.display_name.clone()
            } else {
                a.model_id.clone()
            }
        })
        .unwrap_or_else(|| "claude-sonnet-4-5".into());
    json!({
        "modelName": first,
        "modelId": first,
    })
}

pub fn allowed_model_intents_payload(configs: &ConfigManager) -> Value {
    let cfg = configs.current();
    let intents: Vec<String> = cfg
        .model_adapters
        .iter()
        .filter(|a| !a.disabled)
        .map(|a| a.id.clone())
        .collect();
    json!({ "modelIntents": intents })
}

/// 向用户选择的服务转发协议请求，账号凭据只能由已认证的控制面提供。
pub async fn forward_to_upstream(
    http: &reqwest::Client,
    target_base_url: &str,
    req: Request,
    extra_auth: Option<&str>,
) -> Response {
    let base = target_base_url.trim().trim_end_matches('/');
    let path_and_query = if extra_auth.is_some() {
        req.uri()
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/")
    } else {
        req.uri().path()
    };
    let target_url = format!("{base}{path_and_query}");

    let method = req.method().clone();
    let incoming_headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(err) => {
            return (StatusCode::BAD_GATEWAY, format!("read body failed: {err}")).into_response();
        }
    };

    let mut out_headers = HeaderMap::new();
    for (name, value) in &incoming_headers {
        // 只转发协议所需字段，不把客户端 Cookie 或认证头交给补全站点。
        if !matches!(
            name.as_str(),
            "content-type"
                | "content-encoding"
                | "accept"
                | "accept-encoding"
                | "connect-protocol-version"
                | "connect-timeout-ms"
                | "connect-content-encoding"
                | "connect-accept-encoding"
                | "grpc-encoding"
                | "grpc-accept-encoding"
                | "te"
        ) {
            continue;
        }
        out_headers.append(name.clone(), value.clone());
    }
    if let Some(auth) = extra_auth
        && let Ok(val) = HeaderValue::from_str(auth)
    {
        out_headers.insert(header::AUTHORIZATION, val);
    }

    let resp = match http
        .request(method, &target_url)
        .headers(out_headers)
        .body(body_bytes)
        .timeout(Duration::from_secs(120))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("上游请求失败：{}", err.without_url()),
            )
                .into_response();
        }
    };

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.bytes().await.unwrap_or_default();
    let mut out = Response::new(Body::from(bytes));
    *out.status_mut() = status;
    for (name, value) in &resp_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection" | "transfer-encoding" | "set-cookie"
        ) {
            continue;
        }
        out.headers_mut().append(name.clone(), value.clone());
    }
    out
}

/// Builds a shared `reqwest::Client` that honours the system/env proxy.
#[allow(deprecated)]
pub fn build_upstream_http_client() -> reqwest::Client {
    let resolver = Arc::new(cursor_platform::netproxy::Resolver::default());
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .proxy(reqwest::Proxy::custom(move |url| resolver.proxy_for(url)))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Returns a JSON health payload.
pub fn json_ok(payload: Value) -> Response {
    connect_json_response(StatusCode::OK, payload)
}
