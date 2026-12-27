use std::sync::Arc;

use cursor_backend::config::{ConfigManager, ModelAdapterConfig, default_config};
use cursor_backend::server::BackendHost;
use cursor_backend::{
    broker::{Event, Opening},
    connect::{Decoder, END_STREAM, encode},
};
use cursor_proto::agent::v1::{BidiPollRequest, BidiPollResponse, BidiRequestId};
use prost::Message;

async fn call_stream(base: &str, method: &str, message: impl Message) -> Vec<(u8, Vec<u8>)> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/agent.v1.AgentService/{method}"))
        .header("content-type", "application/connect+proto")
        .timeout(std::time::Duration::from_secs(4))
        .body(encode(0, &message.encode_to_vec()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    if method == "RunPoll" {
        assert_eq!(
            response.headers()["x-cursor-agent-transport-mode"],
            "http1_poll"
        );
    }
    let mut decoder = Decoder::default();
    decoder.push(&response.bytes().await.unwrap());
    let mut frames = Vec::new();
    while let Some((flags, data)) = decoder.next(4096).unwrap() {
        frames.push((flags, data.to_vec()));
    }
    frames
}

#[tokio::test]
async fn grok_build_subscriptions_use_bidi_ids_and_poll_offsets() {
    let mut cfg = default_config();
    cfg.backend_listen_addr = "127.0.0.1:0".into();
    let root = std::env::temp_dir().join(format!("cursor-transport-{}", std::process::id()));
    let host = BackendHost::new(&root, Arc::new(ConfigManager::in_memory(cfg)), None).unwrap();
    let base = format!("http://{}", host.start().await.unwrap());
    let broker = host.service().broker();
    let request = BidiRequestId {
        request_id: "test-stream".into(),
    };
    let id = request.request_id.as_str();
    broker.open(Opening::new(id)).unwrap();
    let heartbeat = cursor_backend::service::heartbeat_server_message();
    let send = || {
        broker
            .publish(
                id,
                Event {
                    message: Some(heartbeat.clone()),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    send();
    let poll = |start| BidiPollRequest {
        request_id: Some(request.clone()),
        start_request: Some(start),
    };
    let first = call_stream(&base, "RunPoll", poll(true)).await;
    assert_eq!(first.len(), 2);
    let first = BidiPollResponse::decode(first[0].1.as_slice()).unwrap();
    assert_eq!(first.seqno, 0);
    assert_eq!(first.data, hex::encode(heartbeat.encode_to_vec()));
    send();
    broker.complete(id, "", "").unwrap();
    let second = call_stream(&base, "RunPoll", poll(false)).await;
    assert_eq!(second.len(), 3);
    assert_eq!(
        BidiPollResponse::decode(second[0].1.as_slice())
            .unwrap()
            .seqno,
        1
    );
    let eof = BidiPollResponse::decode(second[1].1.as_slice()).unwrap();
    assert_eq!((eof.seqno, eof.eof), (2, Some(true)));
    let events = call_stream(&base, "RunSSE", request.clone()).await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].1, heartbeat.encode_to_vec());
    assert_eq!(events[2].0, END_STREAM);
    let empty = call_stream(&base, "RunSSE", BidiRequestId::default()).await;
    assert!(String::from_utf8_lossy(&empty[0].1).contains("invalid_argument"));
    let invalid = call_stream(
        &base,
        "Run",
        cursor_proto::agent::v1::AgentClientMessage::default(),
    )
    .await;
    assert!(String::from_utf8_lossy(&invalid[0].1).contains("invalid_argument"));
    host.stop().await;
}

async fn read_json(resp: reqwest::Response) -> serde_json::Value {
    let bytes = resp.bytes().await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn account_calls_need_official_service_and_tab_needs_explicit_destination() {
    use axum::{Router, http::StatusCode, routing::post};
    let mut cfg = default_config();
    cfg.backend_listen_addr = "127.0.0.1:0".into();
    let configs = Arc::new(ConfigManager::in_memory(cfg));
    let root = std::env::temp_dir().join(format!("cursor-account-route-{}", std::process::id()));
    let host = BackendHost::new(&root, Arc::clone(&configs), None).unwrap();
    let addr = host.start().await.unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    for path in [
        "/auth/poll",
        "/auth/stripe_profile",
        "/auth/has_valid_payment_method",
        "/oauth/token",
        "/aiserver.v1.AuthService/GetEmail",
        "/aiserver.v1.DashboardService/GetPlanInfo",
        "/aiserver.v1.DashboardService/GetManagedSkills",
    ] {
        let response = client
            .post(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let route = "/aiserver.v1.AiService/StreamCpp";
    let url = format!("http://{addr}{route}?test=value");
    assert_eq!(
        client.post(&url).send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let upstream = Router::new().route(
        route,
        post(|req: axum::extract::Request| async move {
            assert!(req.uri().query().is_none());
            for key in [
                "authorization",
                "cookie",
                "x-api-key",
                "proxy-authorization",
            ] {
                assert!(req.headers().get(key).is_none());
            }
            assert_eq!(req.headers()["connect-protocol-version"], "1");
            assert_eq!(
                axum::body::to_bytes(req.into_body(), 1024).await.unwrap(),
                "demo"
            );
            StatusCode::OK
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let mut cfg = configs.current();
    cfg.backend_listen_addr = addr.to_string();
    cfg.tab_server.base_url = format!("http://{local}");
    configs.save(&cfg).unwrap();
    let response = client
        .post(url)
        .header("authorization", "Bearer test")
        .header("cookie", "test")
        .header("x-api-key", "test")
        .header("proxy-authorization", "test")
        .header("connect-protocol-version", "1")
        .body("demo")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    server.abort();
    host.stop().await;
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn backend_host_starts_serves_health_compat_and_stops() {
    let mut cfg = default_config();
    cfg.backend_listen_addr = "127.0.0.1:0".into();
    cfg.model_adapters.push(ModelAdapterConfig {
        id: "demo-1".into(),
        display_name: "Demo Sonnet".into(),
        kind: "anthropic".into(),
        model_id: "claude-sonnet-4-5".into(),
        context_window_tokens: 200_000,
        ..Default::default()
    });
    let configs = Arc::new(ConfigManager::in_memory(cfg));
    let root = std::env::temp_dir().join(format!("cursor-backend-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);

    let host = BackendHost::new(&root, configs, None).expect("host new");
    let addr = host.start().await.expect("host start");
    assert!(host.is_running());
    host.health_check().await.expect("healthz ok");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // /agent/v1/models
    let models = read_json(
        client
            .get(format!("{base}/agent/v1/models"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(models["models"][0]["id"], "demo-1");

    // /byok/v1/models
    let byok = read_json(
        client
            .get(format!("{base}/byok/v1/models"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(byok["data"][0]["id"], "demo-1");

    // /aiserver.v1.AiService/GetServerConfig (Connect JSON)
    let sc = read_json(
        client
            .post(format!("{base}/aiserver.v1.AiService/GetServerConfig"))
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        !sc["indexingConfig"]["defaultUserPathEncryptionKey"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );

    // /aiserver.v1.AiService/GetServerConfig (Connect binary protobuf)
    let sc_proto_resp = client
        .post(format!("{base}/aiserver.v1.AiService/GetServerConfig"))
        .header("content-type", "application/proto")
        .body(Vec::<u8>::new())
        .send()
        .await
        .unwrap();
    assert_eq!(sc_proto_resp.status(), 200);
    assert_eq!(
        sc_proto_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/proto")
    );
    let sc_proto_bytes = sc_proto_resp.bytes().await.unwrap();
    assert!(
        !sc_proto_bytes.is_empty(),
        "binary proto response must be non-empty"
    );

    // /aiserver.v1.ComposerSuggestionsService/ClassifyDraft (Connect unary JSON)
    let draft_resp = client
        .post(format!(
            "{base}/aiserver.v1.ComposerSuggestionsService/ClassifyDraft"
        ))
        .header("content-type", "application/json")
        .body(r#"{"draft":"rust backend","candidates":[{"kind":"project","id":"p1","text":"rust backend"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(draft_resp.status(), 200);
    let draft_json = read_json(draft_resp).await;
    assert_eq!(draft_json["model"], "local-lexical-v1");

    host.stop().await;
    assert!(!host.is_running());

    // promptsync save/load roundtrip
    let data_root = root.join("data");
    cursor_backend::promptsync::save(
        &data_root,
        "agent",
        &cursor_backend::promptsync::FetchResult {
            source: "GetChatPrompt".into(),
            content: "Hello native prompt".into(),
            token_count: 12,
        },
    )
    .expect("save prompt");
    let (loaded, meta) = cursor_backend::promptsync::load(&data_root, "agent").expect("load");
    assert_eq!(loaded, "Hello native prompt");
    assert_eq!(meta.unwrap().token_count, 12);

    // BackgroundShellRegistry lifecycle
    let shells = host.service().background_shells();
    shells.register("sh-1", "cargo test", ".");
    shells.append_output("sh-1", "ok\n", "");
    shells.mark_exited("sh-1", 0);
    let rec = shells.get("sh-1").unwrap();
    assert!(rec.exited);
    assert_eq!(rec.exit_code, Some(0));
    assert_eq!(rec.stdout, "ok\n");

    let _ = std::fs::remove_dir_all(&root);
}
