//! Drives the proxy the way Cursor does: CONNECT, TLS against the local CA, then
//! requests that must reach a backend on this machine.

use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use cursor_platform::{certs::CertificateAuthority, netproxy::Resolver};
use cursor_proxy::{ProxyConfig, ProxyHandle, UPSTREAM_URL_HEADER, parse_backend_url};
use futures_util::StreamExt;
use http_body_util::{BodyExt, StreamBody, combinators::BoxBody};
use hyper::{Request, Response, body::Frame, body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};

/// Echoes the request body frame by frame, then sends a trailer.
async fn echo_backend() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service_fn(echo))
                    .await;
            });
        }
    });
    address
}

async fn echo(
    request: Request<Incoming>,
) -> Result<Response<BoxBody<Bytes, hyper::Error>>, Infallible> {
    let upstream = request.headers().get(UPSTREAM_URL_HEADER).cloned();
    let version = format!("{:?}", request.version());
    let path = request.uri().path().to_string();
    let (sender, mut receiver) = mpsc::channel::<Result<Frame<Bytes>, hyper::Error>>(8);
    tokio::spawn(async move {
        let mut body = request.into_body();
        while let Some(Ok(frame)) = body.frame().await {
            if let Ok(data) = frame.into_data() {
                let _ = sender.send(Ok(Frame::data(data))).await;
            }
        }
        let mut trailers = hyper::HeaderMap::new();
        trailers.insert("grpc-status", "0".parse().unwrap());
        let _ = sender.send(Ok(Frame::trailers(trailers))).await;
    });
    let frames = futures_util::stream::poll_fn(move |cx| receiver.poll_recv(cx));
    let mut response = Response::new(BodyExt::boxed(StreamBody::new(frames)));
    if let Some(upstream) = upstream {
        response.headers_mut().insert("x-seen-upstream", upstream);
    }
    response
        .headers_mut()
        .insert("x-seen-version", version.parse().unwrap());
    response
        .headers_mut()
        .insert("x-seen-path", path.parse().unwrap());
    Ok(response)
}

struct Fixture {
    proxy: ProxyHandle,
    client: reqwest::Client,
    authority: Arc<CertificateAuthority>,
    dir: std::path::PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("cursor-proxy-{name}-{}", std::process::id()));
    let authority = Arc::new(
        CertificateAuthority::load_or_create(&dir.join("ca.crt"), &dir.join("ca.key")).unwrap(),
    );
    let backend = echo_backend().await;
    let proxy = cursor_proxy::start(
        "127.0.0.1:0".parse().unwrap(),
        ProxyConfig {
            authority: authority.clone(),
            backend: parse_backend_url(&format!("http://{backend}/ignored?x=1")).unwrap(),
            policy: Arc::new(|| true),
            resolver: Arc::new(Resolver::default()),
        },
    )
    .await
    .unwrap();
    let root = reqwest::Certificate::from_pem(authority.cert_pem().as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", proxy.address())).unwrap())
        .tls_certs_only([root])
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    Fixture {
        proxy,
        client,
        authority,
        dir,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn relays_cursor_requests_to_the_backend_with_the_original_url() {
    let fixture = fixture("relay").await;

    let response = fixture
        .client
        .post("https://api2.cursor.sh/aiserver.v1.AiService/Ping?a=1")
        // A client cannot choose where the backend thinks the request came from.
        .header(UPSTREAM_URL_HEADER, "https://evil.example/")
        .body("hello")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["x-seen-upstream"],
        "https://api2.cursor.sh/aiserver.v1.AiService/Ping?a=1"
    );
    assert_eq!(response.headers()["x-seen-version"], "HTTP/1.1");
    assert_eq!(
        response.headers()["x-seen-path"],
        "/aiserver.v1.AiService/Ping"
    );
    assert_eq!(response.text().await.unwrap(), "hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_run_streams_both_ways_over_http2_and_keeps_trailers() {
    let fixture = fixture("duplex").await;
    let (sender, mut receiver) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let body = futures_util::stream::poll_fn(move |cx| receiver.poll_recv(cx));

    let pending = fixture
        .client
        .post("https://api2.cursor.sh/agent.v1.AgentService/Run")
        .body(reqwest::Body::wrap_stream(body))
        .send();
    sender.send(Ok(Bytes::from_static(b"first"))).await.unwrap();
    let response = pending.await.unwrap();
    assert_eq!(response.headers()["x-seen-version"], "HTTP/2.0");

    let mut body = http::Response::<reqwest::Body>::from(response).into_body();
    // The echo arrives while the request is still open.
    let first = body.frame().await.unwrap().unwrap();
    assert_eq!(first.into_data().unwrap(), "first");
    sender
        .send(Ok(Bytes::from_static(b"second")))
        .await
        .unwrap();
    let second = body.frame().await.unwrap().unwrap();
    assert_eq!(second.into_data().unwrap(), "second");
    drop(sender);
    let mut trailers = None;
    while let Some(frame) = body.frame().await {
        if let Ok(found) = frame.unwrap().into_trailers() {
            trailers = Some(found);
        }
    }
    assert_eq!(trailers.expect("trailers")["grpc-status"], "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_message_calls_get_headers_immediately() {
    let fixture = fixture("commit").await;

    let response = fixture
        .client
        .post("https://api2.cursor.sh/aiserver.v1.AiService/WriteGitCommitMessage")
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "application/json");
    let chunks: Vec<_> = response.bytes_stream().collect().await;
    let body: Vec<u8> = chunks.into_iter().flat_map(|c| c.unwrap()).collect();
    assert_eq!(body, b"{}");
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_cors_preflight_locally() {
    let fixture = fixture("cors").await;

    let response = fixture
        .client
        .request(reqwest::Method::OPTIONS, "https://api2.cursor.sh/x")
        .header("origin", "vscode-file://vscode-app")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 204);
    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "vscode-file://vscode-app"
    );
    assert!(!response.headers().contains_key("x-seen-path"));
}

#[tokio::test(flavor = "multi_thread")]
async fn other_hosts_are_tunnelled_untouched() {
    let fixture = fixture("tunnel").await;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = server.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.unwrap();
        let mut buffer = [0; 4];
        stream.read_exact(&mut buffer).await.unwrap();
        stream.write_all(&buffer).await.unwrap();
    });

    let mut client = TcpStream::connect(fixture.proxy.address()).await.unwrap();
    client
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        reply.push(client.read_u8().await.unwrap());
    }
    assert!(reply.starts_with(b"HTTP/1.1 200"));
    client.write_all(b"ping").await.unwrap();
    let mut echoed = [0; 4];
    client.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_frees_the_port() {
    let fixture = fixture("stop").await;
    let address = fixture.proxy.address();
    let authority = fixture.authority.clone();
    let proxy = cursor_proxy::start(
        "127.0.0.1:0".parse().unwrap(),
        ProxyConfig {
            authority,
            backend: parse_backend_url("http://127.0.0.1:1").unwrap(),
            policy: Arc::new(|| true),
            resolver: Arc::new(Resolver::default()),
        },
    )
    .await
    .unwrap();
    let second = proxy.address();
    assert_ne!(address, second);

    proxy.stop().await;

    TcpListener::bind(second).await.expect("port is free again");
}

#[test]
fn only_cursor_hosts_count_as_relay_hosts() {
    for host in ["api2.cursor.sh", "API3.Cursor.SH:443", "x.y.cursor.sh"] {
        assert!(cursor_proxy::is_relay_host(host), "{host}");
    }
    for host in [
        "cursor.sh",
        "evilcursor.sh",
        "cursor.sh.evil.com",
        "[::1]:443",
        "",
    ] {
        assert!(!cursor_proxy::is_relay_host(host), "{host}");
    }
}
