//! The local HTTPS proxy Cursor is pointed at (Go `internal/mitm`).
//!
//! `CONNECT` to one of Cursor's hosts is terminated with a certificate from the
//! local CA and each request is relayed to the backend, with the original URL in
//! [`UPSTREAM_URL_HEADER`]. Every other destination is tunnelled untouched.
//!

#![forbid(unsafe_code)]

mod forward;
pub mod grok;
pub mod mirror;
mod tunnel;

use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Duration,
};

use cursor_platform::{certs::CertificateAuthority, netproxy::Resolver};
use hyper::{Method, Request, Response, body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
};
use rustls::{
    ServerConfig,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use url::Url;

pub use forward::{ProxyBody, is_local_cors_preflight};

/// Tells the backend where the request was originally going.
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";

/// Decides, per request, whether Cursor's traffic is served locally.
pub trait RoutingPolicy: Send + Sync + 'static {
    /// `false` leaves Cursor talking to its official servers.
    fn routes_locally(&self) -> bool;

    /// Optional Grok Build routing mode (`"local"`, `"profile"`, `"native"`).
    fn grok_build_mode(&self) -> String {
        String::new()
    }
}

impl<F: Fn() -> bool + Send + Sync + 'static> RoutingPolicy for F {
    fn routes_locally(&self) -> bool {
        self()
    }
}

/// Whether `host` (optionally with a port) is one of Cursor's relay hosts.
pub fn is_relay_host(host: &str) -> bool {
    let host = host.trim().to_lowercase();
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => match host.split_once(':') {
            Some((name, port)) if !port.contains(':') => name,
            _ => &host,
        },
    };
    name.ends_with(".cursor.sh")
}

#[derive(Debug)]
pub enum ProxyError {
    InvalidBackendUrl(String),
    Io(io::Error),
    Client(reqwest::Error),
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBackendUrl(why) => write!(f, "invalid backend URL: {why}"),
            Self::Io(e) => write!(f, "proxy socket: {e}"),
            Self::Client(e) => write!(f, "proxy HTTP client: {e}"),
        }
    }
}

impl std::error::Error for ProxyError {}

impl From<io::Error> for ProxyError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Parses the backend address, keeping only scheme, host and port.
pub fn parse_backend_url(raw: &str) -> Result<Url, ProxyError> {
    let invalid = |why: &str| ProxyError::InvalidBackendUrl(why.to_string());
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(invalid("base URL is empty"));
    }
    let mut url = Url::parse(raw).map_err(|e| invalid(&e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("scheme must be http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("base URL host is empty"));
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// What the proxy needs to run.
pub struct ProxyConfig {
    pub authority: Arc<CertificateAuthority>,
    pub backend: Url,
    pub policy: Arc<dyn RoutingPolicy>,
    /// Outbound proxy settings for traffic leaving the machine.
    pub resolver: Arc<Resolver>,
}

pub(crate) struct Shared {
    tls: TlsAcceptor,
    backend: RwLock<Url>,
    policy: Arc<dyn RoutingPolicy>,
    resolver: Arc<Resolver>,
    clients: forward::Clients,
    mirror: Option<Arc<mirror::MirrorRecorder>>,
}

impl Shared {
    fn backend(&self) -> Url {
        self.backend
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A running proxy. Dropping it stops accepting and closes its connections.
pub struct ProxyHandle {
    shared: Arc<Shared>,
    address: SocketAddr,
    shutdown: CancellationToken,
    accept_loop: Option<JoinHandle<()>>,
}

impl ProxyHandle {
    /// The address actually bound, also when port 0 was requested.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn backend(&self) -> Url {
        self.shared.backend()
    }

    pub fn set_backend(&self, url: Url) {
        *self
            .shared
            .backend
            .write()
            .unwrap_or_else(|e| e.into_inner()) = url;
    }

    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.accept_loop.take() {
            let _ = task.await;
        }
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Binds `listen` and serves until the handle is stopped or dropped.
pub async fn start(listen: SocketAddr, config: ProxyConfig) -> Result<ProxyHandle, ProxyError> {
    start_with_mirror(listen, config, None).await
}

/// Binds `listen` with an optional `MirrorRecorder` for capturing mirrored hosts.
pub async fn start_with_mirror(
    listen: SocketAddr,
    config: ProxyConfig,
    mirror: Option<Arc<mirror::MirrorRecorder>>,
) -> Result<ProxyHandle, ProxyError> {
    let mut tls = ServerConfig::builder_with_provider(Arc::new(ring_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(LeafResolver {
            authority: config.authority,
            mirror: mirror.clone(),
        }));
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let shared = Arc::new(Shared {
        tls: TlsAcceptor::from(Arc::new(tls)),
        backend: RwLock::new(config.backend),
        policy: config.policy,
        clients: forward::Clients::new(config.resolver.clone()).map_err(ProxyError::Client)?,
        resolver: config.resolver,
        mirror,
    });
    let listener = TcpListener::bind(listen).await?;
    let address = listener.local_addr()?;
    let shutdown = CancellationToken::new();
    let accept_loop = tokio::spawn(accept(listener, shared.clone(), shutdown.clone()));
    Ok(ProxyHandle {
        shared,
        address,
        shutdown,
        accept_loop: Some(accept_loop),
    })
}

async fn accept(listener: TcpListener, shared: Arc<Shared>, shutdown: CancellationToken) {
    loop {
        let accepted = tokio::select! {
            () = shutdown.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, _)) => {
                let (shared, shutdown) = (shared.clone(), shutdown.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        () = shutdown.cancelled() => {}
                        () = serve_client(stream, shared, shutdown.clone()) => {}
                    }
                });
            }
            Err(error) => {
                // Usually transient (out of descriptors); do not spin on it.
                tracing::warn!(%error, "proxy accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// The plain-HTTP side: `CONNECT` requests and absolute-form HTTP requests.
async fn serve_client(stream: TcpStream, shared: Arc<Shared>, shutdown: CancellationToken) {
    let service = service_fn(move |request: Request<Incoming>| {
        let (shared, shutdown) = (shared.clone(), shutdown.clone());
        async move {
            let response = if request.method() == Method::CONNECT {
                connect(request, shared, shutdown)
            } else {
                forward::plain(request, &shared).await
            };
            Ok::<_, Infallible>(response)
        }
    });
    let result = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
    if let Err(error) = result {
        tracing::debug!(%error, "proxy client connection ended");
    }
}

fn connect(
    request: Request<Incoming>,
    shared: Arc<Shared>,
    shutdown: CancellationToken,
) -> Response<ProxyBody> {
    let Some(authority) = request.uri().authority().cloned() else {
        return forward::text(http::StatusCode::BAD_REQUEST, "missing authority");
    };
    let mirror_host = shared
        .mirror
        .as_ref()
        .is_some_and(|m| m.should_capture_host(authority.host()));
    let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
    let direct = matches!(
        host.as_str(),
        "authenticator.cursor.sh" | "prod.authentication.cursor.sh" | "tunnel.cursor.sh"
    ) || host.ends_with(".tunnel.cursor.sh");
    let intercept = !direct
        && ((is_relay_host(authority.host()) && shared.policy.routes_locally()) || mirror_host);
    tokio::spawn(async move {
        let upgraded = match hyper::upgrade::on(request).await {
            Ok(upgraded) => TokioIo::new(upgraded),
            Err(error) => return tracing::debug!(%error, "CONNECT upgrade failed"),
        };
        let work = async {
            if intercept {
                serve_intercepted(upgraded, authority.clone(), shared).await;
            } else if let Err(error) = tunnel::run(upgraded, &authority, &shared.resolver).await {
                tracing::debug!(%error, host = %authority, "tunnel ended");
            }
        };
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = work => {}
        }
    });
    Response::new(forward::empty())
}

/// TLS termination for a Cursor host, speaking HTTP/2 or HTTP/1.1 as negotiated.
async fn serve_intercepted(
    client: TokioIo<hyper::upgrade::Upgraded>,
    authority: http::uri::Authority,
    shared: Arc<Shared>,
) {
    let stream = match shared.tls.accept(client).await {
        Ok(stream) => stream,
        Err(error) => {
            return tracing::warn!(%error, host = %authority, "TLS handshake with client failed");
        }
    };
    let service = service_fn(move |request: Request<Incoming>| {
        let (shared, authority) = (shared.clone(), authority.clone());
        async move { Ok::<_, Infallible>(forward::intercepted(request, &authority, &shared).await) }
    });
    if let Err(error) = auto::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!(%error, "intercepted connection ended");
    }
}

struct LeafResolver {
    authority: Arc<CertificateAuthority>,
    mirror: Option<Arc<mirror::MirrorRecorder>>,
}

impl std::fmt::Debug for LeafResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LeafResolver")
    }
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?;
        let allowed = is_relay_host(name)
            || self
                .mirror
                .as_ref()
                .is_some_and(|m| m.should_capture_host(name));
        if !allowed {
            return None;
        }
        let leaf = self
            .authority
            .leaf_for(name)
            .inspect_err(|error| tracing::error!(%error, name, "issue leaf certificate"))
            .ok()?;
        let key = rustls::crypto::ring::sign::any_supported_type(&leaf.key).ok()?;
        Some(Arc::new(CertifiedKey::new(leaf.chain.clone(), key)))
    }
}

/// Ring builds without the native toolchain aws-lc needs on Windows.
#[allow(deprecated)]
pub(crate) fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}
