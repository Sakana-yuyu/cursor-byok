//! Reading the results out of the search engines' pages.

use std::sync::LazyLock;

use cursor_proto::agent::v1 as agent;
use regex::Regex;
use reqwest::Url;
use scraper::{ElementRef, Html, Selector};

use crate::bridge::results::truncate;

use super::{BAIDU_HOST, page};

/// How many results are passed on.
pub(super) const KEPT: usize = 5;
/// How many a page is read for.
const PARSED: usize = 8;
const ABSTRACT_CHARS: usize = 300;
const PAYLOAD_BYTES: usize = 16 * 1024;
const TITLE_BYTES: usize = 512;
const SNIPPET_BYTES: usize = 2 * 1024;

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a constant pattern")
}

fn selector(source: &str) -> Selector {
    Selector::parse(source).expect("a constant selector")
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The results of DuckDuckGo's plain HTML page.
pub(super) fn duck(body: &str) -> Vec<agent::WebSearchReference> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r#"(?is)<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
    });
    static SNIPPET: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r#"(?is)<(?:a|div)[^>]*class="[^"]*result__snippet[^"]*"[^>]*>(.*?)</(?:a|div)>"#)
    });
    let mut snippets = SNIPPET.captures_iter(body).take(PARSED);
    LINK.captures_iter(body)
        .take(PARSED)
        .filter_map(|link| {
            // Taken in step with the links, whether or not this one is kept.
            let snippet = snippets
                .next()
                .map(|snippet| page::plain_text(&snippet[1]))
                .unwrap_or_default();
            let title = page::plain_text(&link[2]);
            let url = page::unescape(&link[1]).trim().to_string();
            (!title.is_empty() && !url.is_empty()).then_some(agent::WebSearchReference {
                title,
                url,
                chunk: snippet,
            })
        })
        .collect()
}

/// The results of Baidu's page.
pub(super) fn baidu(body: &str) -> Vec<agent::WebSearchReference> {
    Html::parse_document(body)
        .select(&selector("#content_left > div"))
        .filter(|result| result.value().classes().any(|class| class == "c-container"))
        .filter_map(baidu_result)
        .take(PARSED)
        .collect()
}

fn text_of(element: Option<ElementRef<'_>>) -> String {
    element.map_or_else(String::new, |element| element.text().collect())
}

fn lines(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(['\r', '\n'])
        .map(collapse)
        .filter(|line| !line.is_empty())
}

fn baidu_result(result: ElementRef<'_>) -> Option<agent::WebSearchReference> {
    let first = |source| result.select(&selector(source)).next();
    let href = |source| {
        first(source)
            .and_then(|link| link.attr("href"))
            .unwrap_or_default()
    };
    let whole: String = result.text().collect();

    let mut title = collapse(&text_of(first("h3")));
    if title.is_empty() {
        title = lines(&whole).next().unwrap_or_default();
    }
    let mut url = href("h3 a");
    if url.is_empty() {
        url = href("a");
    }
    let url = url.trim();
    if title.is_empty() || url.is_empty() {
        return None;
    }

    let child = result
        .children()
        .filter_map(ElementRef::wrap)
        .find(|child| child.value().name() == "div");
    let mut summary = collapse(&text_of(first(".c-abstract")));
    if summary.is_empty() {
        summary = collapse(&text_of(child));
    }
    if summary.is_empty() {
        summary = lines(&whole).skip(1).collect::<Vec<_>>().join(" ");
    }
    Some(agent::WebSearchReference {
        title,
        url: absolute(url),
        chunk: summary.chars().take(ABSTRACT_CHARS).collect(),
    })
}

/// Completes a link that leaves out Baidu's scheme or host.
pub(super) fn absolute(url: &str) -> String {
    let url = url.trim();
    if url.starts_with("//") {
        format!("https:{url}")
    } else if url.starts_with('/') {
        format!("{BAIDU_HOST}{url}")
    } else {
        url.to_string()
    }
}

/// Whether a link only forwards to the result through Baidu.
pub(super) fn is_forwarding(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    (host == "baidu.com" || host.ends_with(".baidu.com"))
        && url.path().to_lowercase().starts_with("/link")
}

fn format(term: &str, references: &[agent::WebSearchReference]) -> String {
    let mut lines = vec![
        format!("Title: Web search results for query: {}", term.trim()),
        "Content: Links:".to_string(),
    ];
    lines.extend(
        references
            .iter()
            .enumerate()
            .map(|(index, r)| format!("{}. [{}]({})", index + 1, r.title.trim(), r.url.trim())),
    );
    let snippets: Vec<_> = references
        .iter()
        .map(|r| r.chunk.trim())
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| format!("- {chunk}"))
        .collect();
    if !snippets.is_empty() {
        lines.push(String::new());
        lines.push(snippets.join("\n"));
    }
    lines.join("\n")
}

/// The results and their text for the model, cut down to what is replayed.
pub(super) fn replay(
    term: &str,
    mut references: Vec<agent::WebSearchReference>,
) -> (Vec<agent::WebSearchReference>, String) {
    let original = format(term, &references).len();
    let mut cut = false;
    for reference in &mut references {
        let title = truncate("WebSearch title", &reference.title, TITLE_BYTES);
        let chunk = truncate("WebSearch snippet", &reference.chunk, SNIPPET_BYTES);
        cut |= title != reference.title || chunk != reference.chunk;
        reference.title = title;
        reference.chunk = chunk;
    }
    let mut payload = format(term, &references);
    if payload.len() > PAYLOAD_BYTES {
        cut = true;
        payload = truncate("WebSearch", &payload, PAYLOAD_BYTES);
    }
    // The last result carries the notice, so that it survives in the chat too.
    let shown = payload.len();
    if cut && let Some(last) = references.last_mut() {
        let notice = format!(
            "[truncated: WebSearch result exceeded {PAYLOAD_BYTES} bytes; showing {shown} of {original} bytes]"
        );
        last.chunk = format!("{}\n\n{notice}", last.chunk).trim().to_string();
        payload = truncate("WebSearch", &format(term, &references), PAYLOAD_BYTES);
    }
    (references, payload)
}
