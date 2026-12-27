//! Which pages may be fetched, and how one is turned into text for the model.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;
use std::time::Duration;

use dom_query::Document;
use dom_smoothie::Readability;
use regex::Regex;
use reqwest::Url;
use scraper::Html;

use crate::bridge::results::truncate;

const MARKDOWN_BYTES: usize = 32 * 1024;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);

/// The URL, if it is one of the public web: the model must not be able to read
/// this machine or its network.
pub(super) async fn check(raw: &str) -> Result<Url, String> {
    let url = parse(raw)?;
    let host = url.host_str().unwrap_or_default();
    if is_blocked(host) || resolves_to_blocked(host).await {
        return Err("web fetch host is not public-web accessible".into());
    }
    Ok(url)
}

fn parse(raw: &str) -> Result<Url, String> {
    const SCHEMES: &str = "web fetch only supports http and https urls";
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("web fetch url is required".into());
    }
    let url = Url::parse(raw).map_err(|e| match e {
        url::ParseError::RelativeUrlWithoutBase => SCHEMES.to_string(),
        url::ParseError::EmptyHost => "web fetch url host is required".to_string(),
        e => format!("web fetch invalid url: {e}"),
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(SCHEMES.into());
    }
    Ok(url)
}

fn is_private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.octets()[..3] == [224, 0, 0]
                // Carrier-grade NAT, where overlay networks such as Tailscale live.
                || u32::from(v4) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                // Multicast of link scope.
                || v6.segments()[0] & 0xff0f == 0xff02
        }
    }
}

/// Whether a host as written names this machine or a private address.
pub(super) fn is_blocked(host: &str) -> bool {
    let host = host.to_lowercase();
    let host = host.trim_matches(['[', ']']);
    host == "localhost" || host.ends_with(".localhost") || host.parse().is_ok_and(is_private)
}

/// A public name may still point inward. This is not checked when connecting,
/// because through a proxy the connection goes to the proxy; a name that does
/// not resolve here is left for the proxy to resolve.
async fn resolves_to_blocked(host: &str) -> bool {
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return false;
    }
    let lookup = tokio::net::lookup_host((host, 0));
    match tokio::time::timeout(RESOLVE_TIMEOUT, lookup).await {
        Ok(Ok(mut addresses)) => addresses.any(|address| is_private(address.ip())),
        _ => false,
    }
}

fn media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase()
}

pub(super) fn is_text(content_type: &str) -> bool {
    let kind = media_type(content_type);
    kind.starts_with("text/")
        || kind.ends_with("+xml")
        || kind.ends_with("+json")
        || matches!(kind.as_str(), "application/xml" | "application/json")
}

pub(super) fn is_html(content_type: &str) -> bool {
    matches!(
        media_type(content_type).as_str(),
        "text/html" | "application/xhtml+xml" | ""
    )
}

/// A guess at the type of a body that came without one.
fn sniff(body: &[u8]) -> &'static str {
    let head = body[..body.len().min(512)].trim_ascii_start();
    let starts = |tag: &str| {
        head.get(..tag.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(tag.as_bytes()))
    };
    let html = [
        "<!doctype html",
        "<html",
        "<head",
        "<script",
        "<iframe",
        "<h1",
        "<div",
        "<font",
        "<table",
        "<a",
        "<style",
        "<title",
        "<b",
        "<body",
        "<br",
        "<p",
        "<!--",
    ];
    let closed = |tag: &str| matches!(head.get(tag.len()), Some(b' ' | b'>'));
    if html
        .iter()
        .any(|tag| starts(tag) && (*tag == "<!--" || closed(tag)))
    {
        return "text/html; charset=utf-8";
    }
    if starts("<?xml") {
        return "text/xml; charset=utf-8";
    }
    let binary = |byte: &u8| matches!(byte, 0..=8 | 11 | 14..=26 | 28..=31);
    if starts("%PDF-") || head.iter().any(binary) {
        return "application/octet-stream";
    }
    "text/plain; charset=utf-8"
}

/// The body as text, in the encoding the server or the page names.
fn decode(content_type: &str, body: &[u8]) -> String {
    static CHARSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)charset\s*=\s*["']?([a-z0-9_:.-]+)"#).expect("a constant pattern")
    });
    let named = |text: &str| {
        CHARSET
            .captures(text)
            .and_then(|found| encoding_rs::Encoding::for_label(found[1].as_bytes()))
    };
    let encoding = named(content_type)
        .or_else(|| {
            let head = String::from_utf8_lossy(&body[..body.len().min(1024)]);
            is_html(content_type).then(|| named(&head))?
        })
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(body).0.into_owned()
}

/// Character references resolved. The input must hold no tags.
pub(super) fn unescape(text: &str) -> String {
    // Inside a `textarea` markup means nothing, but references still do.
    let fragment = Html::parse_fragment(&format!("<textarea>x{text}</textarea>"));
    let decoded: String = fragment.root_element().text().collect();
    decoded.strip_prefix('x').unwrap_or(&decoded).to_string()
}

/// A piece of markup as one line of text.
pub(super) fn plain_text(markup: &str) -> String {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<[^>]+>").expect("a constant pattern"));
    let text = unescape(&TAG.replace_all(markup, " "));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn title(html: &str) -> String {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("a constant pattern")
    });
    TITLE
        .captures(html)
        .map(|found| plain_text(&found[1]))
        .unwrap_or_default()
}

/// Makes the links and images of a page usable away from it.
pub(super) fn absolute_links(url: &Url, html: &str) -> String {
    let document = Document::from(html);
    for (selector, attribute) in [("a[href]", "href"), ("img[src]", "src")] {
        for element in document.select(selector).iter() {
            let target = element.attr(attribute).unwrap_or_default();
            // A link within the page stays as it is.
            if !target.starts_with('#')
                && let Ok(joined) = url.join(&target)
            {
                element.set_attr(attribute, joined.as_str());
            }
        }
    }
    document.html().to_string()
}

fn to_markdown(html: &str) -> Result<String, String> {
    htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "noscript", "iframe", "template"])
        .build()
        .convert(html)
        .map_err(|e| format!("web fetch markdown conversion failed: {e}"))
}

/// The article of a page and its title, or else the whole page.
fn html_markdown(url: &Url, html: &str) -> Result<(String, String), String> {
    let article = Readability::new(html, Some(url.as_str()), None)
        .and_then(|mut readability| readability.parse());
    if let Ok(article) = article
        && let Ok(markdown) = to_markdown(&article.content)
        && !markdown.trim().is_empty()
    {
        return Ok((markdown, article.title));
    }
    Ok((to_markdown(&absolute_links(url, html))?, title(html)))
}

/// What the model reads of a fetched page.
pub(super) fn document(url: &Url, content_type: &str, body: &[u8]) -> Result<String, String> {
    let content_type = match content_type {
        "" => sniff(body),
        named => named,
    };
    if !is_text(content_type) {
        return Err(format!(
            "web fetch unsupported content type {content_type:?}"
        ));
    }
    let text = decode(content_type, body);
    let (markdown, name) = if is_html(content_type) {
        html_markdown(url, &text)?
    } else {
        (text, String::new())
    };
    let markdown = markdown.trim();
    if markdown.is_empty() {
        return Err("web fetch returned empty markdown".into());
    }
    let name = match name.trim() {
        "" => url.as_str(),
        name => name,
    };
    let payload = format!("Title: {name}\nURL: {url}\n\nContent:\n{markdown}");
    Ok(truncate("WebFetch", &payload, MARKDOWN_BYTES))
}
