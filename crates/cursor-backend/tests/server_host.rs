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
    while let Some((flags, data)) = decoder.next(1024 * 1024).unwrap() {
        frames.push((flags, data.to_vec()));
    }
    frames
}

async fn append_agent_message(
    base: &str,
    id: &str,
    seq: i64,
    message: cursor_proto::agent::v1::agent_client_message::Message,
) {
    use cursor_proto::{agent::v1::AgentClientMessage, aiserver::v1 as api};
    let payload = api::BidiAppendRequest {
        request_id: Some(api::BidiRequestId {
            request_id: id.into(),
        }),
        append_seqno: seq,
        data_binary: AgentClientMessage {
            message: Some(message),
        }
        .encode_to_vec(),
        ..Default::default()
    };
    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/aiserver.v1.BidiService/BidiAppend"))
        .header("content-type", "application/proto")
        .header("x-cursor-client-app", "glass")
        .timeout(std::time::Duration::from_secs(5))
        .body(payload.encode_to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
}

#[tokio::test]
async fn bidi_append_waits_for_missing_packets_and_discards_late_retries() {
    use cursor_proto::aiserver::v1 as api;
    let root = std::env::temp_dir().join(format!("cursor-order-{:032x}", rand::random::<u128>()));
    let host = BackendHost::new(
        &root,
        Arc::new(ConfigManager::in_memory(default_config())),
        None,
    )
    .unwrap();
    let make_packet = |id: &str, seq| api::BidiAppendRequest {
        request_id: Some(api::BidiRequestId {
            request_id: id.into(),
        }),
        append_seqno: seq,
        ..Default::default()
    };
    let service = host.service();
    let later = make_packet("one", 2);
    let mut waiting = Box::pin(service.handle_bidi_append(&later));
    assert!(
        futures_util::poll!(waiting.as_mut()).is_pending(),
        "缺少首包时第二包不可抢先处理"
    );
    service
        .handle_bidi_append(&make_packet("two", 1))
        .await
        .unwrap();
    service
        .handle_bidi_append(&make_packet("one", 0))
        .await
        .unwrap();
    assert!(futures_util::poll!(waiting.as_mut()).is_pending());
    service
        .handle_bidi_append(&make_packet("one", 1))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
        .await
        .unwrap()
        .unwrap();
    let mut stale = make_packet("one", 1);
    stale.data = "invalid".into();
    service
        .handle_bidi_append(&stale)
        .await
        .expect("旧序号应在解析前丢弃");
    stale.append_seqno = 3;
    assert!(service.handle_bidi_append(&stale).await.is_err());
    service
        .handle_bidi_append(&make_packet("one", 4))
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ChatCase {
    Success,
    ContextTooSmall,
    WireTooLarge,
    Unauthorized,
    BlobRejected,
    BlobTimeout,
}

#[tokio::test]
async fn grok_build_chat_routes_selected_model_and_completes_after_blob_acks() {
    check_grok_chat(ChatCase::Success, 64_000).await;
}

#[tokio::test]
async fn grok_build_first_turn_fits_a_32k_window_with_agent_tools() {
    check_grok_chat(ChatCase::Success, 32_768).await;
}

#[tokio::test]
async fn grok_build_tiny_window_rejects_before_provider_call() {
    check_grok_chat(ChatCase::ContextTooSmall, 8192).await;
}

#[tokio::test]
async fn grok_build_rejects_oversized_final_body_before_provider_call() {
    check_grok_chat(ChatCase::WireTooLarge, 32_768).await;
}

#[tokio::test]
async fn grok_build_chat_sanitizes_an_upstream_authentication_error() {
    check_grok_chat(ChatCase::Unauthorized, 64_000).await;
}

#[tokio::test]
async fn grok_build_chat_rejects_failed_checkpoint_ack() {
    check_grok_chat(ChatCase::BlobRejected, 64_000).await;
}

#[tokio::test]
async fn grok_build_chat_times_out_a_missing_checkpoint_ack() {
    check_grok_chat(ChatCase::BlobTimeout, 64_000).await;
}

async fn check_grok_chat(case: ChatCase, window: u32) {
    use axum::{Router, body::Bytes, http::StatusCode, routing::post};
    use cursor_proto::agent::v1::{
        self as agent, agent_client_message::Message as Client,
        agent_server_message::Message as Server, conversation_action::Action,
        kv_client_message::Message::SetBlobResult,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let upstream = Router::new().route("/v1/chat/completions", post(move |body: Bytes| async move {
        tx.send(serde_json::from_slice::<serde_json::Value>(&body).unwrap()).unwrap();
        if case == ChatCase::Unauthorized {
            return (StatusCode::UNAUTHORIZED, [("content-type", "text/plain")], "sensitive-fake-detail");
        }
        (StatusCode::OK, [("content-type", "text/event-stream")], concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"local-reply\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        ))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = default_config();
    cfg.backend_listen_addr = "127.0.0.1:0".into();
    cfg.routing.mode = "local".into();
    cfg.routing.grok_build_model_id = "test-choice".into();
    cfg.routing.grok_build_effort = "low".into();
    cfg.model_adapters = vec![ModelAdapterConfig {
        id: "test-choice".into(),
        source: "third_party".into(),
        kind: "openai".into(),
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        display_name: "本地验证".into(),
        model_id: "test-upstream".into(),
        reasoning_effort: "high".into(),
        context_window_tokens: i64::from(window),
        api_key: "local-only".into(),
        tooltip_data: "Local".into(),
        ..Default::default()
    }];
    if case == ChatCase::WireTooLarge {
        // 仅最终请求包含的额外参数也必须受上下文上限约束。
        cfg.model_adapters[0].open_ai_extra_params_enabled = true;
        cfg.model_adapters[0].open_ai_extra_params_json =
            serde_json::json!({"metadata":{"data":"sensitive-fake-detail".repeat(5000)}})
                .to_string();
    }
    let task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let root = std::env::temp_dir().join(format!(
        "cursor-chat-{case:?}-{:032x}",
        rand::random::<u128>()
    ));
    let host = BackendHost::new(&root, Arc::new(ConfigManager::in_memory(cfg)), None).unwrap();
    let base = format!("http://{}", host.start().await.unwrap());
    let id = "chat-grok";
    let action = Action::UserMessageAction(agent::UserMessageAction {
        user_message: Some(agent::UserMessage {
            message_id: "first".into(),
            text: "local-question".into(),
            mode: agent::AgentMode::Agent as i32,
            ..Default::default()
        }),
        ..Default::default()
    });
    let run = Client::RunRequest(agent::AgentRunRequest {
        conversation_id: Some("local-roundtrip".into()),
        requested_model: Some(agent::RequestedModel {
            model_id: "client-choice".into(),
            ..Default::default()
        }),
        action: Some(agent::ConversationAction {
            action: Some(action),
            ..Default::default()
        }),
        ..Default::default()
    });
    if case == ChatCase::Success {
        // 首次响应丢失时客户端会并发重发同一条消息。
        tokio::join!(
            append_agent_message(&base, id, 1, run.clone()),
            append_agent_message(&base, id, 1, run.clone())
        );
    } else {
        append_agent_message(&base, id, 1, run.clone()).await;
    }
    let mut replies = 0;
    let mut seq = 1;
    let mut eof = false;
    let mut failure = None;
    for i in 0..12 {
        let frames = call_stream(
            &base,
            "RunPoll",
            BidiPollRequest {
                request_id: Some(BidiRequestId {
                    request_id: id.into(),
                }),
                start_request: Some(i == 0),
            },
        )
        .await;
        for (flags, frame) in frames {
            if flags == END_STREAM {
                let end: serde_json::Value = serde_json::from_slice(&frame).unwrap();
                if let Some(error) = end.get("error") {
                    failure = Some(error.clone());
                }
                continue;
            }
            let part = BidiPollResponse::decode(frame.as_slice()).unwrap();
            if part.eof == Some(true) {
                eof = true;
                break;
            }
            let msg = agent::AgentServerMessage::decode(hex::decode(part.data).unwrap().as_slice())
                .unwrap();
            if msg == cursor_backend::events::text_delta("local-reply") {
                replies += 1;
            }
            if let Some(Server::KvServerMessage(kv)) = msg.message {
                if case == ChatCase::BlobTimeout {
                    continue;
                }
                let error = (case == ChatCase::BlobRejected && replies > 0).then(|| agent::Error {
                    message: "sensitive-fake-detail".into(),
                });
                seq += 1;
                append_agent_message(
                    &base,
                    id,
                    seq,
                    Client::KvClientMessage(agent::KvClientMessage {
                        id: kv.id,
                        message: Some(SetBlobResult(agent::SetBlobResult { error })),
                    }),
                )
                .await;
            }
        }
        if eof || failure.is_some() {
            break;
        }
    }
    if matches!(case, ChatCase::ContextTooSmall | ChatCase::WireTooLarge) {
        let error = failure.expect("真实超限应返回明确的错误");
        assert!(!error.to_string().contains("sensitive-fake-detail"));
        assert_eq!(error["code"], "resource_exhausted", "{error}");
        assert!(error["message"].as_str().unwrap().contains("上下文"));
        assert!(rx.try_recv().is_err(), "真实超限不应发送渠道请求");
        assert_eq!(replies, 0);
        assert!(host.service().broker().active_requests().is_empty());
        let usage = host.service().usage().snapshot().unwrap();
        assert_eq!(usage.totals.provider_calls, 0);
        assert_eq!(usage.totals.invalid_turns_total, 1);
        host.stop().await;
        task.abort();
        let _ = std::fs::remove_dir_all(root);
        return;
    }
    let body = rx
        .try_recv()
        .unwrap_or_else(|_| panic!("本地渠道未收到请求，窗口 {window}，终止状态 {failure:?}"));
    assert_eq!(body["model"], "test-upstream");
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["stream"], true);
    assert!(body["messages"].to_string().contains("local-question"));
    assert!(rx.try_recv().is_err(), "一次对话不应重复请求渠道");
    assert!(host.service().broker().active_requests().is_empty());
    let usage = host.service().usage().snapshot().unwrap();
    assert_eq!(usage.totals.provider_calls, 1);
    assert_eq!(usage.totals.turns_total, 1);
    assert_eq!(
        usage.totals.valid_turns_total,
        i64::from(case == ChatCase::Success)
    );
    assert_eq!(
        usage.totals.invalid_turns_total,
        i64::from(case != ChatCase::Success)
    );
    let channel = usage
        .events()
        .iter()
        .find(|event| event.kind == "provider_call")
        .unwrap();
    if case == ChatCase::Unauthorized {
        assert_eq!(channel.status, "provider_error");
    } else {
        assert_eq!(channel.provider, "openai");
        assert_eq!(channel.model, "test-upstream");
        assert_eq!(channel.logical_model, "本地验证");
        assert!(channel.base_url.starts_with("http://127.0.0.1:"));
        assert!(!channel.base_url.contains("/v1"));
        assert!(channel.duration_ms >= channel.ttft_ms);
    }
    assert!(
        !serde_json::to_string(&usage)
            .unwrap()
            .contains("sensitive-fake-detail")
    );
    assert_eq!(replies, i32::from(case != ChatCase::Unauthorized));
    if case == ChatCase::Success {
        assert_eq!(failure, None);
        assert!(seq > 1, "对话需同步检查点");
        assert!(eof, "收到检查点确认后必须结束本轮");
        append_agent_message(&base, id, 1, run).await;
        assert!(host.service().broker().active_requests().is_empty());
        let saved = host
            .service()
            .store()
            .load("local-roundtrip")
            .unwrap()
            .unwrap();
        assert_eq!(saved.token_details_max_tokens, window);
    } else {
        assert!(!eof, "失败的对话不应以正常 EOF 结束");
        let error = failure.expect("渠道或检查点失败后需发送错误");
        assert!(!error.to_string().contains("sensitive-fake-detail"));
        if case == ChatCase::Unauthorized {
            assert_eq!(error["code"], "unavailable");
        } else {
            assert_eq!(error["code"], "internal");
        }
    }
    host.stop().await;
    task.abort();
    let _ = std::fs::remove_dir_all(root);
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
