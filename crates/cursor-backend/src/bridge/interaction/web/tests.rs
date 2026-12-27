use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use cursor_proto::agent::v1 as agent;
use serde_json::{Value, json};

use super::*;

fn references(list: &[agent::WebSearchReference]) -> Value {
    list.iter()
        .map(|r| json!({"title": r.title, "url": r.url, "chunk": r.chunk}))
        .collect()
}

fn parsed(value: &Value) -> Vec<agent::WebSearchReference> {
    let text = |value: &Value| value.as_str().unwrap().to_string();
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|r| agent::WebSearchReference {
            title: text(&r["title"]),
            url: text(&r["url"]),
            chunk: text(&r["chunk"]),
        })
        .collect()
}

#[tokio::test]
async fn parsing_and_limits_match_go() {
    let recorded = include_str!("../../../../tests/golden/interaction_web.jsonl");
    for (number, line) in recorded.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let input = case["in"].as_str().unwrap_or_default();
        let output = match case["fn"].as_str().unwrap() {
            "duck" => references(&search::duck(input)),
            "baidu" => references(&search::baidu(input)),
            "replay" => {
                let term = case["in"]["term"].as_str().unwrap();
                let (kept, payload) = search::replay(term, parsed(&case["in"]["references"]));
                json!({"references": references(&kept), "payload": payload})
            }
            "blocked" => page::is_blocked(input).into(),
            "text_type" => page::is_text(input).into(),
            "html_type" => page::is_html(input).into(),
            "title" => page::title(input).into(),
            "absolute" => search::absolute(input).into(),
            "forwarding" => Url::parse(input)
                .is_ok_and(|url| search::is_forwarding(&url))
                .into(),
            "check" => page::check(input).await.err().unwrap_or_default().into(),
            other => panic!("unknown case {other}"),
        };
        assert_eq!(output, case["out"], "case {number}: {line:.600}");
    }
}

/// What the stand-in proxy was asked for.
type Seen = Arc<Mutex<Vec<String>>>;

const BAIDU_PAGE: &str = r#"<div id="content_left">
<div class="c-container"><h3><a href="http://www.baidu.com/link?url=one">First</a></h3>
<div class="c-abstract">About one</div></div></div>"#;

const DUCK_PAGE: &str = r#"<a class="result__a" href="https://duck.example/">Duck</a>
<a class="result__snippet">From the <b>other</b> engine</a>"#;

async fn answer(State(seen): State<Seen>, request: Request) -> axum::response::Response {
    let url = request.uri().to_string();
    let method = request.method().clone();
    seen.lock().unwrap().push(format!("{method} {url}"));
    let html = |body: &str| {
        (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            body.to_string(),
        )
            .into_response()
    };
    let moved = |to: &'static str| (StatusCode::FOUND, [(header::LOCATION, to)]).into_response();
    match request.uri().path() {
        "/baidu" if url.ends_with("=none") => html("<p>nothing</p>"),
        "/baidu" if url.ends_with("=down") => StatusCode::BAD_GATEWAY.into_response(),
        "/baidu" if url.ends_with("=ducks") => html(""),
        "/duck" if url.ends_with("=down") => StatusCode::NOT_FOUND.into_response(),
        "/baidu" if url.ends_with("=many") => {
            let results: String = (1..=7)
                .map(|n| format!(r#"<div class="c-container"><h3><a href="http://www.baidu.com/link?url={n}">R{n}</a></h3></div>"#))
                .collect();
            html(&format!(r#"<div id="content_left">{results}</div>"#))
        }
        "/duck" if url.ends_with("=ducks") => html(
            &(1..=7)
                .map(|n| format!(r#"<a class="result__a" href="https://d.example/{n}">D{n}</a>"#))
                .collect::<String>(),
        ),
        "/duck" => html(DUCK_PAGE),
        "/baidu" => html(BAIDU_PAGE),
        // Refuses to be asked for headers only.
        "/link" if method == "HEAD" => StatusCode::OK.into_response(),
        "/link" => moved("/landing"),
        "/start" => moved("/article"),
        "/loop" => moved("/loop"),
        "/inward" => moved("http://127.0.0.1/secret"),
        "/article" => html(
            r#"<html><head><title>A &amp; B</title></head><body>
<p>Read <a href="/more">more</a> of this.</p></body></html>"#,
        ),
        "/gbk" => (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=gbk"),
            )],
            vec![0xd6u8, 0xd0, 0xce, 0xc4],
        )
            .into_response(),
        "/bare" => axum::body::Body::from("<!DOCTYPE html><title>Bare</title><p>No type given</p>")
            .into_response(),
        "/pdf" => ([(header::CONTENT_TYPE, "application/pdf")], "%PDF-1.7").into_response(),
        "/empty" => StatusCode::OK.into_response(),
        "/huge" => "x".repeat(BODY_BYTES + 10).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A `Web` whose every request goes to a local server, so that public-looking
/// names can be fetched without any network.
async fn web() -> (Web, Seen) {
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(answer).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let builder = reqwest::Client::builder().proxy(reqwest::Proxy::all(proxy).unwrap());
    let mut web = Web::build(builder).unwrap();
    web.baidu = "http://search.invalid/baidu?wd=".into();
    web.duck = "http://search.invalid/duck?q=".into();
    (web, seen)
}

async fn search(web: &Web, term: &str) -> (String, agent::web_search_result::Result) {
    let request = WebRequest::Search(agent::WebSearchArgs {
        search_term: term.into(),
        tool_call_id: "call-1".into(),
    });
    let (payload, call) = web.carry_out(request).await;
    let Some(Tool::WebSearchToolCall(call)) = call.tool else {
        panic!("not a search");
    };
    assert_eq!(call.args.unwrap().search_term, term);
    (payload, call.result.unwrap().result.unwrap())
}

#[tokio::test]
async fn searching_asks_baidu_and_unwraps_its_links() {
    let (web, seen) = web().await;
    let (payload, result) = search(&web, " two words ").await;
    assert_eq!(
        payload,
        "Title: Web search results for query: two words\nContent: Links:\n1. [First](http://www.baidu.com/landing)\n\n- About one"
    );
    let agent::web_search_result::Result::Success(success) = result else {
        panic!("{payload}");
    };
    assert_eq!(success.references[0].url, "http://www.baidu.com/landing");
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "GET http://search.invalid/baidu?wd=two+words",
            "HEAD http://www.baidu.com/link?url=one",
            "GET http://www.baidu.com/link?url=one",
        ]
    );
}

#[tokio::test]
async fn searching_falls_back_and_reports_failure() {
    let (web, _) = web().await;
    let (payload, _) = search(&web, "none").await;
    assert!(payload.ends_with("1. [Duck](https://duck.example/)\n\n- From the other engine"));

    let (payload, result) = search(&web, "down").await;
    assert_eq!(
        payload,
        "web search failed: baidu=http status 502, duckduckgo=http status 404"
    );
    assert!(matches!(result, agent::web_search_result::Result::Error(e) if e.error == payload));

    let (payload, _) = search(&web, "  ").await;
    assert_eq!(payload, "web search search_term is required");
}

#[tokio::test]
async fn fetching_follows_redirects_and_renders_the_page() {
    let (web, _) = web().await;
    let request = WebRequest::Fetch(agent::WebFetchArgs {
        url: " http://site.invalid/start ".into(),
        tool_call_id: "call-1".into(),
    });
    let (payload, call) = web.carry_out(request).await;
    let Some(Tool::WebFetchToolCall(call)) = call.tool else {
        panic!("not a fetch");
    };
    let Some(agent::web_fetch_result::Result::Success(success)) = call.result.unwrap().result
    else {
        panic!("{payload}");
    };
    assert_eq!(success.url, " http://site.invalid/start ");
    assert_eq!(success.markdown, payload);
    assert!(payload.starts_with("Title: A & B\nURL: http://site.invalid/start\n\nContent:\n"));
    assert!(
        payload.contains("[more](http://site.invalid/more)"),
        "{payload}"
    );
}

#[tokio::test]
async fn fetching_reads_other_kinds_of_body() {
    let (web, _) = web().await;
    let fetch = async |path: &str| web.fetch(&format!("http://site.invalid{path}")).await;

    assert!(fetch("/gbk").await.unwrap().ends_with("Content:\n中文"));
    let bare = fetch("/bare").await.unwrap();
    assert!(bare.starts_with("Title: Bare\n"), "{bare}");
    assert!(bare.contains("No type given"), "{bare}");

    let huge = fetch("/huge").await.unwrap();
    assert!(huge.len() <= 32 * 1024);
    // No more of the body than the limit was read.
    let head = "Title: http://site.invalid/huge\nURL: http://site.invalid/huge\n\nContent:\n";
    assert!(huge.contains("[truncated: WebFetch result exceeded 32768 bytes"));
    assert!(huge.ends_with(&format!("of {} bytes]", head.len() + BODY_BYTES)));

    assert_eq!(
        fetch("/pdf").await.unwrap_err(),
        r#"web fetch unsupported content type "application/pdf""#
    );
    assert_eq!(
        fetch("/empty").await.unwrap_err(),
        "web fetch returned empty body"
    );
    assert_eq!(
        fetch("/missing").await.unwrap_err(),
        "web fetch http status 404"
    );
}

#[tokio::test]
async fn fetching_stays_on_the_public_web() {
    let (web, seen) = web().await;
    let fetch = async |url: &str| web.fetch(url).await.unwrap_err();
    let refused = "web fetch host is not public-web accessible";

    assert_eq!(fetch("http://127.0.0.1/").await, refused);
    // Other spellings of the same address.
    assert_eq!(fetch("http://2130706433/").await, refused);
    assert_eq!(fetch("http://0x7f.1/").await, refused);
    assert!(seen.lock().unwrap().is_empty());

    assert_eq!(fetch("http://site.invalid/inward").await, refused);
    assert_eq!(*seen.lock().unwrap(), ["GET http://site.invalid/inward"]);

    seen.lock().unwrap().clear();
    assert_eq!(
        fetch("http://site.invalid/loop").await,
        "web fetch stopped after 10 redirects"
    );
    assert_eq!(seen.lock().unwrap().len(), 10);
}

#[tokio::test]
async fn only_the_first_results_are_kept() {
    let (web, seen) = web().await;
    let (payload, _) = search(&web, "many").await;
    assert!(
        payload.contains("5. [R5]") && !payload.contains("[R6]"),
        "{payload}"
    );
    // Only the links that are kept are unwrapped.
    let unwrapped = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with("HEAD"))
        .count();
    assert_eq!(unwrapped, 5);

    let (payload, _) = search(&web, "ducks").await;
    assert!(
        payload.contains("5. [D5]") && !payload.contains("[D6]"),
        "{payload}"
    );
}

#[test]
fn a_whole_page_keeps_usable_links() {
    let url = Url::parse("https://site.example/dir/page").unwrap();
    let body = r##"<a href="#top">up</a> <a href="next">on</a> <img src="/i.png">"##;
    let linked = page::absolute_links(&url, body);
    assert!(linked.contains(r##"href="#top""##), "{linked}");
    assert!(
        linked.contains(r#"href="https://site.example/dir/next""#),
        "{linked}"
    );
    assert!(
        linked.contains(r#"src="https://site.example/i.png""#),
        "{linked}"
    );
}
