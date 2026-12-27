//! Local External API mounted under `/byok/v1` (Go `internal/backend/externalapi`).
//!
//! Performs protocol-isomorphic native forwarding for `/chat/completions`,
//! `/responses`, and `/messages` without projecting through internal agent events.

use std::time::Duration;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};

use crate::config::{ConfigManager, ModelAdapterConfig};
use crate::server::compat::connect_json_response;

const REQUEST_BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalProtocol {
    Chat,
    Responses,
    Messages,
}

impl ExternalProtocol {
    fn endpoint_suffix(self) -> &'static str {
        match self {
            Self::Chat => "/chat/completions",
            Self::Responses => "/responses",
            Self::Messages => "/messages",
        }
    }
}

/// Constant-time byte slice equality.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_supplied_key(headers: &HeaderMap) -> String {
    if let Some(val) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = auth.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            return rest.trim().to_string();
        }
    }
    String::new()
}

/// Validates external API enablement and API key when configured.
pub fn authorize(configs: &ConfigManager, headers: &HeaderMap) -> Result<(), Response> {
    let ext = configs.current().external_api;
    if !ext.enabled {
        return Err(connect_json_response(
            StatusCode::FORBIDDEN,
            json!({ "error": { "message": "external API is disabled" } }),
        ));
    }
    let expected = ext.api_key.trim();
    if expected.is_empty() {
        return Err(connect_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": { "message": "外部 API 已开启但尚未设置 API Key" } }),
        ));
    }
    let supplied = extract_supplied_key(headers);
    if !ct_eq(supplied.as_bytes(), expected.as_bytes()) {
        return Err(connect_json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": { "message": "invalid API key" } }),
        ));
    }
    Ok(())
}

fn resolve_adapter(configs: &ConfigManager, requested_model: &str) -> Option<ModelAdapterConfig> {
    let cfg = configs.current();
    let wanted = requested_model.trim();
    cfg.model_adapters.into_iter().find(|a| {
        !a.disabled
            && (wanted.is_empty()
                || a.id.eq_ignore_ascii_case(wanted)
                || a.display_name.eq_ignore_ascii_case(wanted)
                || a.model_id.eq_ignore_ascii_case(wanted))
    })
}

/// Forwards `/byok/v1/{chat/completions,responses,messages}` natively to the matched adapter.
pub async fn forward_native(
    configs: &ConfigManager,
    http: &reqwest::Client,
    protocol: ExternalProtocol,
    req: Request,
) -> Response {
    if let Err(resp) = authorize(configs, req.headers()) {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(req.into_body(), REQUEST_BODY_LIMIT).await {
        Ok(b) => b,
        Err(err) => {
            return connect_json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": { "message": format!("read request body: {err}") } }),
            );
        }
    };
    let mut payload: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(err) => {
            return connect_json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": { "message": format!("invalid JSON body: {err}") } }),
            );
        }
    };
    let requested_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let Some(adapter) = resolve_adapter(configs, &requested_model) else {
        return connect_json_response(
            StatusCode::NOT_FOUND,
            json!({ "error": { "message": format!("model not found: {requested_model}") } }),
        );
    };

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".into(), Value::String(adapter.model_id.clone()));
    }
    let base = adapter.base_url.trim().trim_end_matches('/');
    let suffix = protocol.endpoint_suffix();
    let target_url = if base.ends_with(suffix) {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}{suffix}")
    } else {
        format!("{base}/v1{suffix}")
    };

    let out_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut out_req = http
        .post(&target_url)
        .header(header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(600))
        .body(out_bytes);

    let key = adapter.api_key.trim();
    if !key.is_empty() {
        if protocol == ExternalProtocol::Messages || adapter.kind.eq_ignore_ascii_case("anthropic")
        {
            out_req = out_req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        } else {
            out_req = out_req.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
    }

    match out_req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let resp_headers = resp.headers().clone();
            let body_stream = Body::from_stream(resp.bytes_stream());
            let mut out = Response::new(body_stream);
            *out.status_mut() = status;
            if let Some(ct) = resp_headers.get(header::CONTENT_TYPE) {
                out.headers_mut().insert(header::CONTENT_TYPE, ct.clone());
            } else {
                out.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
            }
            out
        }
        Err(err) => connect_json_response(
            StatusCode::BAD_GATEWAY,
            json!({ "error": { "message": format!("upstream forward failed: {err}") } }),
        ),
    }
}
