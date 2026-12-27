//! Carries out an approved `WebSearch` or `WebFetch`.
//!
//! Port of `interaction_web.go` and `baidusearch.go`.

mod page;
mod search;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use cursor_platform::netproxy::Resolver;
use cursor_proto::agent::v1 as agent;
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Method, Response, Url};

use agent::tool_call::Tool;

use super::WebRequest;

const BAIDU_HOST: &str = "https://www.baidu.com";
const BAIDU_SEARCH: &str = "https://www.baidu.com/s?ie=utf-8&tn=baidu&wd=";
const DUCK_SEARCH: &str = "https://html.duckduckgo.com/html/?q=";

/// For a whole exchange, redirects and body included.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Unwrapping a result link is not worth waiting long for.
const UNWRAP_TIMEOUT: Duration = Duration::from_secs(6);
const BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REQUESTS: usize = 10;

/// What the model reads and what the chat shows.
pub type Finished = (String, agent::ToolCall);

#[derive(Debug, Clone)]
pub struct Web {
    http: reqwest::Client,
    baidu: String,
    duck: String,
}

impl Web {
    /// Follows the system and environment proxy settings.
    pub fn new(resolver: Arc<Resolver>) -> Result<Self, reqwest::Error> {
        Self::build(
            reqwest::Client::builder()
                .proxy(reqwest::Proxy::custom(move |url| resolver.proxy_for(url))),
        )
    }

    #[allow(deprecated)]
    fn build(builder: reqwest::ClientBuilder) -> Result<Self, reqwest::Error> {
        // The first installer wins; any provider already present is equally fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Ok(Self {
            // Redirects are followed by hand, so that each one can be checked.
            http: builder
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            baidu: BAIDU_SEARCH.into(),
            duck: DUCK_SEARCH.into(),
        })
    }

    /// Does what was approved and describes the finished call. Failures are
    /// results too: the model is told what went wrong.
    pub async fn carry_out(&self, request: WebRequest) -> Finished {
        let (payload, tool) = match request {
            WebRequest::Search(args) => {
                use agent::web_search_result::Result as Out;
                let (payload, result) = match self.search(args.search_term.trim()).await {
                    Ok((references, payload)) => (
                        payload,
                        Out::Success(agent::WebSearchSuccess { references }),
                    ),
                    Err(error) => (error.clone(), Out::Error(agent::WebSearchError { error })),
                };
                let call = agent::WebSearchToolCall {
                    args: Some(args),
                    result: Some(agent::WebSearchResult {
                        result: Some(result),
                    }),
                };
                (payload, Tool::WebSearchToolCall(call))
            }
            WebRequest::Fetch(args) => {
                use agent::web_fetch_result::Result as Out;
                let url = args.url.clone();
                let (payload, result) = match self.fetch(url.trim()).await {
                    Ok(markdown) => (
                        markdown.clone(),
                        Out::Success(agent::WebFetchSuccess {
                            url,
                            markdown,
                            ..Default::default()
                        }),
                    ),
                    Err(error) => (
                        error.clone(),
                        Out::Error(agent::WebFetchError { url, error }),
                    ),
                };
                let call = agent::WebFetchToolCall {
                    args: Some(args),
                    result: Some(agent::WebFetchResult {
                        result: Some(result),
                    }),
                };
                (payload, Tool::WebFetchToolCall(call))
            }
        };
        let call = agent::ToolCall {
            tool: Some(tool),
            ..Default::default()
        };
        (payload, call)
    }

    /// Baidu first, DuckDuckGo if that yields nothing.
    async fn search(&self, term: &str) -> Result<(Vec<agent::WebSearchReference>, String), String> {
        if term.is_empty() {
            return Err("web search search_term is required".into());
        }
        let baidu = match self.search_baidu(term).await {
            Ok(references) => Ok(references),
            Err(error) => match self.search_duck(term).await {
                Ok(references) => Ok(references),
                Err(second) => Err(format!(
                    "web search failed: baidu={error}, duckduckgo={second}"
                )),
            },
        };
        baidu.map(|references| search::replay(term, references))
    }

    async fn search_page(
        &self,
        base: &str,
        term: &str,
        headers: HeaderMap,
    ) -> Result<String, String> {
        let query: String = url::form_urlencoded::byte_serialize(term.as_bytes()).collect();
        let url = Url::parse(&format!("{base}{query}")).map_err(|e| e.to_string())?;
        within(TIMEOUT, async {
            let response = self.get(url, headers, false).await?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("http status {}", status.as_u16()));
            }
            let body = read(response, BODY_BYTES).await?;
            Ok(String::from_utf8_lossy(&body).into_owned())
        })
        .await
    }

    async fn search_baidu(&self, term: &str) -> Result<Vec<agent::WebSearchReference>, String> {
        let headers = headers(&[
            (
                header::USER_AGENT,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/68.0.3440.106 Safari/537.36",
            ),
            (
                header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,image/apng,*/*;q=0.8",
            ),
            (header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8"),
            (header::REFERER, "https://www.baidu.com/"),
        ]);
        let body = self.search_page(&self.baidu, term, headers).await?;
        let mut references = search::baidu(&body);
        if references.is_empty() {
            return Err("baidu returned no parseable results".into());
        }
        references.truncate(search::KEPT);
        for reference in &mut references {
            reference.url = self.unwrap_link(&reference.url).await;
        }
        Ok(references)
    }

    async fn search_duck(&self, term: &str) -> Result<Vec<agent::WebSearchReference>, String> {
        let headers = headers(&[(header::USER_AGENT, "cursor-local-agent/1.0")]);
        let body = self.search_page(&self.duck, term, headers).await?;
        let mut references = search::duck(&body);
        if references.is_empty() {
            return Err("web search returned no parseable results".into());
        }
        references.truncate(search::KEPT);
        Ok(references)
    }

    /// Where one of Baidu's forwarding links leads; the link itself if that
    /// cannot be told.
    async fn unwrap_link(&self, link: &str) -> String {
        let link = search::absolute(link);
        let Ok(url) = Url::parse(&link) else {
            return link;
        };
        if !search::is_forwarding(&url) {
            return link;
        }
        let headers = headers(&[
            (
                header::USER_AGENT,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0.0.0 Safari/537.36",
            ),
            (header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9"),
            (header::REFERER, "https://www.baidu.com/"),
        ]);
        for method in [Method::HEAD, Method::GET] {
            let request = self
                .http
                .request(method, url.clone())
                .headers(headers.clone());
            let Ok(response) = request.timeout(UNWRAP_TIMEOUT).send().await else {
                continue;
            };
            if let Some(target) = location(&response, &url) {
                return target.into();
            }
        }
        link
    }

    async fn fetch(&self, raw: &str) -> Result<String, String> {
        let url = page::check(raw).await?;
        let headers = headers(&[
            (header::USER_AGENT, "cursor-local-agent/1.0"),
            (
                header::ACCEPT,
                "text/html,application/xhtml+xml,text/plain,application/xml,application/json;q=0.9,*/*;q=0.1",
            ),
        ]);
        let (content_type, body) = within(TIMEOUT, async {
            let response = self.get(url.clone(), headers, true).await?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("web fetch http status {}", status.as_u16()));
            }
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
                .unwrap_or_default();
            Ok((content_type, read(response, BODY_BYTES).await?))
        })
        .await?;
        if body.is_empty() {
            return Err("web fetch returned empty body".into());
        }
        page::document(&url, &content_type, &body)
    }

    /// A `GET` that follows redirects. With `public_only`, every place it is
    /// sent on to must be as public as the first.
    async fn get(
        &self,
        mut url: Url,
        headers: HeaderMap,
        public_only: bool,
    ) -> Result<Response, String> {
        for _ in 0..MAX_REQUESTS {
            let response = self
                .http
                .get(url.clone())
                .headers(headers.clone())
                .send()
                .await
                .map_err(describe)?;
            let Some(target) = location(&response, &url) else {
                return Ok(response);
            };
            url = if public_only {
                page::check(target.as_str()).await?
            } else {
                target
            };
        }
        Err(format!("web fetch stopped after {MAX_REQUESTS} redirects"))
    }
}

fn headers(pairs: &[(header::HeaderName, &'static str)]) -> HeaderMap {
    pairs
        .iter()
        .map(|(name, value)| (name.clone(), HeaderValue::from_static(value)))
        .collect()
}

/// Where a redirect response points.
fn location(response: &Response, from: &Url) -> Option<Url> {
    if !response.status().is_redirection() {
        return None;
    }
    let value = response.headers().get(header::LOCATION)?;
    let value = std::str::from_utf8(value.as_bytes()).ok()?.trim();
    (!value.is_empty()).then(|| from.join(value).ok())?
}

/// At least `limit` bytes of the body if there are that many.
async fn read(mut response: Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await.map_err(describe)? {
            Some(chunk) => body.extend_from_slice(&chunk),
            None => break,
        }
    }
    body.truncate(limit);
    Ok(body)
}

/// The whole chain: the outermost message alone says little.
fn describe(error: reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err("request timed out".into()))
}
