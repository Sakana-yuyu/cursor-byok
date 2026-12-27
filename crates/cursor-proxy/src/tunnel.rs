//! Byte-for-byte relaying for hosts the proxy does not intercept.

use std::{io, time::Duration};

use base64::Engine;
use cursor_platform::netproxy::Resolver;
use http::uri::Authority;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PROXY_REPLY: usize = 16 * 1024;

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub(crate) async fn run(
    mut client: impl AsyncRead + AsyncWrite + Unpin,
    authority: &Authority,
    resolver: &Resolver,
) -> io::Result<()> {
    let host = authority
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = authority.port_u16().unwrap_or(443);
    let proxy = Url::parse(&format!("https://{authority}/"))
        .ok()
        .and_then(|target| resolver.proxy_for(&target));
    let mut server = tokio::time::timeout(CONNECT_TIMEOUT, open(host, port, proxy))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// A connection to `host:port`, through the outbound proxy when there is one.
async fn open(host: &str, port: u16, proxy: Option<Url>) -> io::Result<Box<dyn Stream>> {
    let Some(proxy) = proxy else {
        return Ok(Box::new(TcpStream::connect((host, port)).await?));
    };
    let proxy_host = proxy
        .host_str()
        .ok_or_else(|| io::Error::other("proxy without a host"))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    match proxy.scheme() {
        "socks5" | "socks5h" => {
            let address = (proxy_host, proxy.port().unwrap_or(1080));
            let stream = if proxy.username().is_empty() {
                tokio_socks::tcp::Socks5Stream::connect(address, (host, port)).await
            } else {
                tokio_socks::tcp::Socks5Stream::connect_with_password(
                    address,
                    (host, port),
                    proxy.username(),
                    proxy.password().unwrap_or_default(),
                )
                .await
            };
            Ok(Box::new(stream.map_err(io::Error::other)?))
        }
        "http" => {
            let address = (proxy_host, proxy.port_or_known_default().unwrap_or(80));
            let stream = TcpStream::connect(address).await?;
            Ok(Box::new(http_connect(stream, host, port, &proxy).await?))
        }
        other => Err(io::Error::other(format!(
            "unsupported proxy scheme {other} for tunnelling"
        ))),
    }
}

async fn http_connect(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    proxy: &Url,
) -> io::Result<TcpStream> {
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if !proxy.username().is_empty() {
        let credentials = format!(
            "{}:{}",
            proxy.username(),
            proxy.password().unwrap_or_default()
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
        request.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;

    // Read byte by byte so nothing past the blank line is consumed.
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        if reply.len() >= MAX_PROXY_REPLY {
            return Err(io::Error::other("proxy reply too long"));
        }
        reply.push(stream.read_u8().await?);
    }
    let status = String::from_utf8_lossy(&reply);
    if status.split_whitespace().nth(1) != Some("200") {
        let line = status.lines().next().unwrap_or_default();
        return Err(io::Error::other(format!("proxy refused CONNECT: {line}")));
    }
    Ok(stream)
}
