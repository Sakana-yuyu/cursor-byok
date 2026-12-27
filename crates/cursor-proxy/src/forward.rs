//! Relaying requests, streaming both directions and keeping trailers.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use cursor_platform::netproxy::Resolver;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, uri::Authority};
use http_body_util::{BodyExt, Empty, Full, combinators::UnsyncBoxBody};
use hyper::{Request, Response, body::Incoming};
use url::Url;

use crate::{Shared, UPSTREAM_URL_HEADER};

pub type ProxyBody = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

const BACKEND_HEADER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UPSTREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(60);

/// RPCs the backend only implements over HTTP/2, because they stream both ways.
const HTTP2_PATHS: [&str; 2] = [
    "/agent.v1.AgentService/Run",
    "/aiserver.v1.InferenceService/RunInference",
];

pub(crate) struct Clients {
    backend: reqwest::Client,
    backend_http2: reqwest::Client,
    upstream: reqwest::Client,
}

impl Clients {
    pub(crate) fn new(resolver: Arc<Resolver>) -> Result<Self, reqwest::Error> {
        // The first installer wins; any provider already present is equally fine.
        let _ = crate::ring_provider().install_default();
        let builder = || {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(90))
        };
        Ok(Self {
            backend: builder().no_proxy().http1_only().build()?,
            backend_http2: builder().no_proxy().http2_prior_knowledge().build()?,
            upstream: builder()
                .proxy(reqwest::Proxy::custom(move |url| resolver.proxy_for(url)))
                .build()?,
        })
    }
}

pub(crate) fn empty() -> ProxyBody {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}

pub(crate) fn text(status: StatusCode, message: &'static str) -> Response<ProxyBody> {
    let body = Full::new(Bytes::from_static(message.as_bytes()))
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    response
}

/// Whether `request` is a browser preflight the proxy answers itself.
pub fn is_local_cors_preflight<B>(request: &Request<B>) -> bool {
    let present = |name: HeaderName| {
        request
            .headers()
            .get(name)
            .is_some_and(|v| !v.as_bytes().trim_ascii().is_empty())
    };
    request.method() == Method::OPTIONS
        && present(header::ORIGIN)
        && present(header::ACCESS_CONTROL_REQUEST_METHOD)
}

fn cors_preflight<B>(request: &Request<B>) -> Response<ProxyBody> {
    let mut response = Response::new(empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    let headers = response.headers_mut();
    let origin = request.headers().get(header::ORIGIN).cloned();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        origin.unwrap_or(HeaderValue::from_static("*")),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET,POST,PUT,PATCH,DELETE,OPTIONS"),
    );
    let requested = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .cloned();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        requested.unwrap_or(HeaderValue::from_static("*")),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
    headers.insert(
        header::VARY,
        HeaderValue::from_static(
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        ),
    );
    response
}

/// Removes headers that describe one connection rather than the message.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|v| v.trim().parse().ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    // gRPC requires `te: trailers` to reach the server.
    let wants_trailers = headers.get(header::TE).is_some_and(|v| v == "trailers");
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
    if wants_trailers {
        headers.insert(header::TE, HeaderValue::from_static("trailers"));
    }
}

/// A request inside an intercepted TLS connection to a Cursor host.
pub(crate) async fn intercepted(
    mut request: Request<Incoming>,
    authority: &Authority,
    shared: &Shared,
) -> Response<ProxyBody> {
    request.headers_mut().remove(UPSTREAM_URL_HEADER);

    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(Authority::as_str))
        .unwrap_or(authority.as_str())
        .to_string();
    let mirror_host = shared
        .mirror
        .as_ref()
        .is_some_and(|m| m.should_capture_host(&host));
    let relay = crate::is_relay_host(&host);
    // Only Cursor relay hosts or explicitly mirrored hosts may use intercepted TLS.
    if !relay && !mirror_host {
        return text(StatusCode::MISDIRECTED_REQUEST, "invalid authority");
    }
    let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
    let Ok(original) = Url::parse(&format!("https://{host}{path}")) else {
        return text(StatusCode::BAD_REQUEST, "invalid request URL");
    };

    let grok_decision = crate::grok::decide_grok_route(
        shared.policy.routes_locally(),
        &shared.policy.grok_build_mode(),
        original.path(),
    );

    // 官方服务的响应保持原样，镜像记录只按显式配置启用。
    if !relay || grok_decision != crate::grok::GrokRouteDecision::LocalBackend {
        if mirror_host && let Some(recorder) = &shared.mirror {
            return send_and_record(
                &shared.clients.upstream,
                request,
                original,
                &host,
                UPSTREAM_HEADER_TIMEOUT,
                recorder,
            )
            .await;
        }
        return send(
            &shared.clients.upstream,
            request,
            original,
            UPSTREAM_HEADER_TIMEOUT,
        )
        .await;
    }
    if is_local_cors_preflight(&request) {
        return cors_preflight(&request);
    }

    let mut target = shared.backend();
    target.set_path(original.path());
    target.set_query(original.query());
    let Ok(original_header) = HeaderValue::from_str(original.as_str()) else {
        return text(StatusCode::BAD_REQUEST, "invalid request URL");
    };
    request
        .headers_mut()
        .insert(UPSTREAM_URL_HEADER, original_header);

    let client = if HTTP2_PATHS.contains(&original.path()) {
        &shared.clients.backend_http2
    } else {
        &shared.clients.backend
    };
    // Cursor gives up on this call after about ten seconds without response
    // headers, while generating the message takes a full model round trip.
    if original.path().ends_with("/WriteGitCommitMessage") {
        return send_headers_first(client.clone(), request, target);
    }
    send(client, request, target, BACKEND_HEADER_TIMEOUT).await
}

/// An absolute-form `http://` request from a client using us as its proxy.
pub(crate) async fn plain(request: Request<Incoming>, shared: &Shared) -> Response<ProxyBody> {
    match Url::parse(&request.uri().to_string()) {
        Ok(target) if target.scheme() == "http" => {
            let timeout = UPSTREAM_HEADER_TIMEOUT;
            send(&shared.clients.upstream, request, target, timeout).await
        }
        _ => text(StatusCode::BAD_REQUEST, "this is a proxy server"),
    }
}

fn outgoing(
    client: &reqwest::Client,
    request: Request<Incoming>,
    target: Url,
) -> reqwest::RequestBuilder {
    let (parts, body) = request.into_parts();
    let mut headers = parts.headers;
    strip_hop_by_hop(&mut headers);
    headers.remove(header::HOST);
    let builder = client.request(parts.method, target).headers(headers);
    if http_body::Body::is_end_stream(&body) {
        builder
    } else {
        builder.body(reqwest::Body::wrap(body))
    }
}

async fn send(
    client: &reqwest::Client,
    request: Request<Incoming>,
    target: Url,
    header_timeout: Duration,
) -> Response<ProxyBody> {
    let shown = format!(
        "{} {}{}",
        request.method(),
        target.authority(),
        target.path()
    );
    // Only the wait for response headers is bounded; streams may run for hours.
    let sent = tokio::time::timeout(header_timeout, outgoing(client, request, target).send());
    match sent.await {
        Ok(Ok(response)) => relay(response),
        Ok(Err(error)) => {
            tracing::error!(error = %error.without_url(), request = shown, "forward failed");
            text(StatusCode::BAD_GATEWAY, "bad gateway")
        }
        Err(_) => {
            tracing::error!(request = shown, "forward timed out");
            text(StatusCode::GATEWAY_TIMEOUT, "gateway timeout")
        }
    }
}

async fn send_and_record(
    client: &reqwest::Client,
    request: Request<Incoming>,
    target: Url,
    host: &str,
    header_timeout: Duration,
    recorder: &crate::mirror::MirrorRecorder,
) -> Response<ProxyBody> {
    let method = request.method().clone();
    let req_headers = request.headers().clone();
    let (parts, body) = request.into_parts();
    let req_bytes = body
        .collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();

    let mut out_headers = parts.headers;
    strip_hop_by_hop(&mut out_headers);
    out_headers.remove(header::HOST);

    let builder = client
        .request(parts.method, target.clone())
        .headers(out_headers)
        .body(req_bytes.clone());

    let sent = tokio::time::timeout(header_timeout, builder.send()).await;
    match sent {
        Ok(Ok(response)) => {
            let status = response.status();
            let resp_headers = response.headers().clone();
            let resp_bytes = response.bytes().await.unwrap_or_default();
            let _ = recorder.record(
                method.as_str(),
                target.as_str(),
                host,
                status.as_u16(),
                &req_headers,
                &resp_headers,
                &req_bytes,
                &resp_bytes,
            );
            let body = Full::new(resp_bytes)
                .map_err(|never| match never {})
                .boxed_unsync();
            let mut out = Response::new(body);
            *out.status_mut() = status;
            let mut clean_headers = resp_headers;
            strip_hop_by_hop(&mut clean_headers);
            *out.headers_mut() = clean_headers;
            out
        }
        Ok(Err(error)) => {
            tracing::error!(error = %error.without_url(), "mirror forward failed");
            text(StatusCode::BAD_GATEWAY, "bad gateway")
        }
        Err(_) => text(StatusCode::GATEWAY_TIMEOUT, "gateway timeout"),
    }
}

fn relay(response: reqwest::Response) -> Response<ProxyBody> {
    let (mut parts, body) = http::Response::<reqwest::Body>::from(response).into_parts();
    strip_hop_by_hop(&mut parts.headers);
    let body = body.map_err(Into::into).boxed_unsync();
    let mut relayed = Response::new(body);
    *relayed.status_mut() = parts.status;
    *relayed.headers_mut() = parts.headers;
    relayed
}

/// Answers `200` at once and streams the backend's body when it arrives. Connect
/// carries failures in the body, so the client still sees them.
fn send_headers_first(
    client: reqwest::Client,
    request: Request<Incoming>,
    target: Url,
) -> Response<ProxyBody> {
    let json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim()
                .to_ascii_lowercase()
                .starts_with("application/json")
        });
    let pending = outgoing(&client, request, target).send();
    // Run the call concurrently so the request body is consumed right away.
    let task = tokio::spawn(tokio::time::timeout(BACKEND_HEADER_TIMEOUT, pending));
    let body = DeferredBody::new(task);
    let mut response = Response::new(body.boxed_unsync());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(if json {
            "application/json"
        } else {
            "application/proto"
        }),
    );
    response
}

type PendingResponse = tokio::task::JoinHandle<
    Result<Result<reqwest::Response, reqwest::Error>, tokio::time::error::Elapsed>,
>;

/// The body of a response that has not arrived yet.
struct DeferredBody {
    pending: Option<PendingResponse>,
    body: Option<reqwest::Body>,
}

impl DeferredBody {
    fn new(pending: PendingResponse) -> Self {
        Self {
            pending: Some(pending),
            body: None,
        }
    }
}

impl Drop for DeferredBody {
    fn drop(&mut self) {
        // The client went away: stop waiting on the backend.
        if let Some(task) = &self.pending {
            task.abort();
        }
    }
}

impl http_body::Body for DeferredBody {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        use std::task::{Poll, ready};

        if let Some(task) = self.pending.as_mut() {
            let outcome = ready!(std::future::Future::poll(std::pin::Pin::new(task), cx));
            self.pending = None;
            let response = outcome??.map_err(reqwest::Error::without_url)?;
            self.body = Some(http::Response::<reqwest::Body>::from(response).into_body());
        }
        match self.body.as_mut() {
            Some(body) => std::pin::Pin::new(body).poll_frame(cx).map_err(Into::into),
            None => Poll::Ready(None),
        }
    }
}
