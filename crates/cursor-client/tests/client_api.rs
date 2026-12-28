use cursor_client::ClientService;
use serde_json::json;

#[tokio::test]
async fn home_delegation_poll_and_cancel_work_before_start() {
    let dir = std::env::temp_dir().join(format!("cursor-home-tasks-{}", std::process::id()));
    let client = ClientService::new(&dir).unwrap();
    let tasks = client.invoke("GetDelegationTaskSnapshots", vec![]).await;
    assert_eq!(tasks.unwrap(), json!([]));
    let canceled = client
        .invoke("CancelDelegationTask", vec![json!("unknown")])
        .await;
    assert_eq!(canceled.unwrap(), json!(false));
    assert!(!client.service_running());
    drop(client);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn live_usage_reaches_home_range_chart_and_request_details_before_shutdown() {
    let root = std::env::temp_dir().join(format!("cursor-live-usage-{}", std::process::id()));
    let client = ClientService::new(&root).unwrap();
    let usage = client.backend().service().usage();
    usage.reset().unwrap();
    for event in [
        json!({"kind":"provider_call","event_id":"one","status":"completed","model":"alpha","at":"2024-01-01T00:00:00Z","input_tokens":12,"output_tokens":3,"cache_read_tokens":4,"cache_write_tokens":2,"usage_present":true,"provider":"openai","base_url":"http://localhost:9600/v1","group_name":"本地渠道"}),
        json!({"kind":"turn_finalized","event_id":"turn-1","status":"completed","at":"2024-01-01T00:01:00Z","input_tokens":12,"output_tokens":3}),
        json!({"kind":"provider_call","event_id":"two","status":"provider_error","at":"2024-01-01T02:00:00Z","model":"beta","error_code":"unavailable","degraded":"test"}),
        json!({"kind":"turn_finalized","event_id":"turn-2","status":"failed","at":"2024-01-01T02:01:00Z"}),
    ] {
        usage
            .upsert_event(serde_json::from_value(event).unwrap())
            .unwrap();
    }
    let home = client
        .invoke("GetHomeMetricsSummary", vec![])
        .await
        .unwrap();
    assert_eq!(home["providerCallsTotal"], 2);
    assert_eq!(home["turnsTotal"], 2);
    assert_eq!(home["validTurnsTotal"], 1);
    assert_eq!(home["invalidTurnsTotal"], 1);
    assert_eq!(home["requestTokensTotal"], 21);
    assert_eq!(home["promptTokensTotal"], 18);
    assert_eq!(home["cacheHitRate"], 0.25);
    let start = 1_704_067_200_000i64;
    let end = start + 2 * 3_600_000;
    let range = vec![json!(start), json!(end), json!("alpha")];
    let summary = client
        .invoke("GetMetricsRangeSummary", range.clone())
        .await
        .unwrap();
    assert_eq!(summary["requestCount"], 1);
    assert_eq!(summary["totalTokens"], 21);
    assert_eq!(summary["turnsTotal"], 1);
    assert_eq!(summary["cacheRate"], 0.25);
    let events = client
        .invoke("GetProviderEvents", range.clone())
        .await
        .unwrap();
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["totalTokens"], 21);
    assert_eq!(events[0]["at"], "2024-01-01T00:00:00Z");
    assert_eq!(events[0]["logicalModel"], "");
    let chart = client
        .invoke("GetMetricsTokenBuckets", range)
        .await
        .unwrap();
    assert_eq!(chart.as_array().unwrap().len(), 2);
    assert_eq!(chart[0]["at"], "2024-01-01T00:00:00Z");
    assert_eq!(chart[0]["totalTokens"], 21);
    assert_eq!(chart[1]["requestCount"], 0);
    assert!(chart[1]["cacheRate"].is_null());
    let station = client
        .invoke("GetProviderSpendSummary", vec![json!(start), json!(end)])
        .await
        .unwrap();
    assert_eq!(station[0]["station"], "本地渠道");
    assert_eq!(station[0]["providerCalls"], 1);
    assert_eq!(station[0]["totalTokens"], 21);
    let page = client
        .invoke("GetRecentRequestMetrics", vec![json!(1), json!(0)])
        .await
        .unwrap();
    assert_eq!(page[0]["eventId"], "two");
    assert_eq!(page[0]["degraded"], "test");
    for (method, expected) in [
        ("GetRecentRequestMetricsCount", 2),
        ("GetRecentRequestMetricsAbnormalCount", 1),
        ("GetRecentRequestMetricsDegradedCount", 1),
    ] {
        assert_eq!(client.invoke(method, vec![]).await.unwrap(), expected);
    }
    let empty = client
        .invoke(
            "GetProviderEvents",
            vec![json!(start), json!(end), json!("beta")],
        )
        .await
        .unwrap();
    assert_eq!(empty, json!([]));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn model_draft_uses_inference_and_rejects_auth_failures() {
    use std::io::{BufRead, BufReader, Write};
    use std::time::{Duration, Instant};
    let dir = std::env::temp_dir().join(format!("cursor-client-inference-{}", std::process::id()));
    let client = ClientService::new(&dir).unwrap();
    for success in [true, false] {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let adapter = json!({
            "id": "draft-model", "type": "openai", "modelID": "local-llm",
            "displayName": "测试渠道", "baseURL": format!("http://{address}/v1"),
            "apiKey": "test-only", "openAIEndpoint": "/v1/chat/completions", "tooltipData": "测试"
        });
        let task = std::thread::spawn(move || {
            server.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut conn = loop {
                match server.accept() {
                    Ok((conn, _)) => break conn,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("本地推理服务没有收到连接 {e}"),
                }
            };
            conn.set_nonblocking(false).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut lines = BufReader::new(&conn).lines();
            assert!(
                lines
                    .next()
                    .unwrap()
                    .unwrap()
                    .starts_with("POST /v1/chat/completions ")
            );
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            let (status, content, body) = if success {
                (
                    "200 OK",
                    "text/event-stream",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
                )
            } else {
                (
                    "401 Unauthorized",
                    "application/json",
                    "{\"error\":{\"message\":\"fake-sensitive-value\"}}",
                )
            };
            write!(conn, "HTTP/1.1 {status}\r\nContent-Type: {content}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let result = client
            .invoke("TestModelAdapter", vec![adapter])
            .await
            .unwrap();
        assert_eq!(result["adapterID"], "draft-model");
        assert_eq!(
            result["status"],
            if success { "success" } else { "error" },
            "{result}"
        );
        task.join().unwrap();
        assert!(!result.to_string().contains("fake-sensitive-value"));
        if !success {
            assert!(result["error"].as_str().unwrap().contains("401"));
        }
        let list = client
            .invoke("GetModelAdapterTestResults", vec![])
            .await
            .unwrap();
        assert_eq!(list[0], result);
    }
    assert!(client.load_user_config().model_adapters.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn saving_other_preferences_keeps_explicit_tab_destination() {
    let dir = std::env::temp_dir().join(format!("cursor-client-tab-{}", std::process::id()));
    let client = ClientService::new(&dir).unwrap();
    let mut cfg = client.load_user_config();
    cfg.tab_server.base_url = "http://127.0.0.1:31000".into();
    client.save_user_config(cfg).unwrap();
    let mut previous = client.invoke("LoadUserConfig", vec![]).await.unwrap();
    assert!(
        previous
            .as_object_mut()
            .unwrap()
            .remove("tabServer")
            .is_some()
    );
    client
        .invoke("SaveUserConfig", vec![previous.clone()])
        .await
        .unwrap();
    assert_eq!(
        client.load_user_config().tab_server.base_url,
        "http://127.0.0.1:31000"
    );
    previous["tabServer"] = json!({"baseURL":""});
    client
        .invoke("SaveUserConfig", vec![previous])
        .await
        .unwrap();
    assert!(client.load_user_config().tab_server.base_url.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn launch_starts_local_services_and_shutdown_releases_both_ports() {
    use std::net::TcpListener;
    let dir = std::env::temp_dir().join(format!("cursor-quit-{}", std::process::id()));
    let client = ClientService::new(&dir).unwrap();
    let mut cfg = client.load_user_config();
    let backend = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.backend_listen_addr = backend.local_addr().unwrap().to_string();
    cfg.proxy_listen_addr = proxy.local_addr().unwrap().to_string();
    client.save_user_config(cfg.clone()).unwrap();
    // 用无效可执行文件检验启动前的就绪检查，不能真的启动本机编辑器。
    let target = dir.join("Cursor.exe");
    std::fs::write(&target, b"not executable").unwrap();
    let args = vec![json!(""), json!(target)];
    drop(backend);
    let err = client
        .invoke("LaunchCursor", args.clone())
        .await
        .unwrap_err();
    assert!(err.contains("已被占用"), "{err}");
    assert!(!client.get_state().backend_running);
    drop(proxy);
    assert!(client.invoke("LaunchCursor", args.clone()).await.is_err());
    assert!(client.get_state().service_running);
    let pending = std::net::TcpStream::connect(&cfg.proxy_listen_addr).unwrap();
    client.begin_shutdown();
    assert!(
        client
            .invoke("LaunchCursor", args)
            .await
            .unwrap_err()
            .contains("退出")
    );
    assert!(client.start_proxy().await.is_err());
    client.stop_proxy().await.unwrap();
    drop(pending);
    assert!(!client.get_state().service_running);
    drop(TcpListener::bind(&cfg.backend_listen_addr).unwrap());
    drop(TcpListener::bind(&cfg.proxy_listen_addr).unwrap());
    drop(client);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn occupied_proxy_port_rolls_back_and_restarting_is_idempotent() {
    use std::net::TcpListener;
    let dir = std::env::temp_dir().join(format!("cursor-client-busy-{}", std::process::id()));
    let client = ClientService::new(&dir).unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let backend_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut cfg = client.load_user_config();
    let occupied = busy.local_addr().unwrap().to_string();
    for (backend, proxy) in [
        (occupied.clone(), backend_port.to_string()),
        (backend_port.to_string(), occupied.clone()),
    ] {
        cfg.backend_listen_addr = backend;
        cfg.proxy_listen_addr = proxy;
        client.save_user_config(cfg.clone()).unwrap();
        let error = client.invoke("StartProxy", vec![]).await.unwrap_err();
        assert!(
            error.starts_with(&format!("本地监听地址 {occupied} 已被占用。")),
            "{error}"
        );
        let state = client.invoke("GetState", vec![]).await.unwrap();
        assert_eq!(state["serviceLastError"], error);
        assert_eq!(state["backendRunning"], false);
        assert_eq!(state["proxyRunning"], false);
    }
    drop(TcpListener::bind(backend_port).unwrap());
    drop(busy);
    for _ in 0..2 {
        let (a, b) = tokio::join!(client.start_proxy(), client.start_proxy());
        assert!(a.unwrap().service_running && b.unwrap().service_running);
        assert!(client.get_state().service_last_error.is_empty());
        client.backend().health_check().await.unwrap();
        let (a, b) = tokio::join!(client.stop_proxy(), client.stop_proxy());
        assert!(!a.unwrap().service_running && !b.unwrap().service_running);
        drop(TcpListener::bind(backend_port).unwrap());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn client_service_start_stop_and_dispatch_all_core_methods() {
    let dir = std::env::temp_dir().join(format!("cursor-client-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let client = ClientService::new(&dir).expect("client new");

    // Pick two free ports in 1..=65535 so tests never collide with running services.
    let backend_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let proxy_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg = client.load_user_config();
    cfg.backend_listen_addr = format!("127.0.0.1:{backend_port}");
    cfg.proxy_listen_addr = format!("127.0.0.1:{proxy_port}");
    client.save_user_config(cfg).expect("save cfg");

    // Start & stop proxy + backend end-to-end.
    let started = client
        .invoke("StartProxy", vec![])
        .await
        .expect("start proxy");
    assert_eq!(started["serviceRunning"], true);
    assert_eq!(started["backendRunning"], true);
    assert_eq!(started["proxyRunning"], true);

    let stopped = client
        .invoke("StopProxy", vec![])
        .await
        .expect("stop proxy");
    assert_eq!(stopped["serviceRunning"], false);

    // Core frontend RPC methods
    for method in [
        "GetState",
        "GetMirrorCaptureStatus",
        "LoadUserConfig",
        "GetHomeMetricsSummary",
        "GetMetricsTokenBuckets",
        "GetProviderSpendSummary",
        "GetRecentRequestMetrics",
        "GetRecentRequestMetricsCount",
        "GetRecentRequestMetricsAbnormalCount",
        "GetRecentRequestMetricsDegradedCount",
        "GetCursorAccountStatus",
        "ListCursorAccounts",
        "GetControlCenterOverview",
        "ListConfigProfiles",
        "GetAgentRuns",
        "ListRequestSources",
        "GetRoutingPolicy",
        "GetRoutingDecisionHistory",
        "GetDelegationConfig",
        "GetCARepairStatus",
        "GetDefenderExclusionState",
        "GetTerminalEnvironmentStatus",
        "LoadDesktopSettings",
        "GetAdRuntime",
        "GetAppVersion",
        "GetFooterAuthorInfo",
        "CheckForUpdates",
    ] {
        client
            .invoke(method, vec![])
            .await
            .unwrap_or_else(|e| panic!("{method} failed: {e}"));
    }

    // Save & list config profile via JSON RPC
    let saved = client
        .invoke(
            "SaveCurrentConfigProfile",
            vec![json!("Default"), json!("desc")],
        )
        .await
        .expect("save profile");
    assert_eq!(saved["name"], "Default");

    let list = client
        .invoke("ListConfigProfiles", vec![])
        .await
        .expect("list profiles");
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Diagnostics, auto-match, diagnostic fixes, executor probing, and routing preview
    let mut cfg2 = client.load_user_config();
    cfg2.model_adapters
        .push(cursor_backend::config::ModelAdapterConfig {
            id: "diag-1".into(),
            display_name: "Diag Claude".into(),
            kind: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            api_key: "sk-test-placeholder".into(),
            tooltip_data: "Claude test".into(),
            model_id: "claude-sonnet-4-5".into(),
            context_window_tokens: 0,
            ..Default::default()
        });
    let diag_raw = cursor_client::ops::diagnose_model_adapters(&cfg2);
    assert!(
        diag_raw.iter().any(|d| d.code == "missing_context_window"),
        "expected missing_context_window diagnostic: {diag_raw:?}"
    );
    let mut cfg_fix = cfg2.clone();
    assert!(cursor_client::ops::apply_diagnostic_fixes(&mut cfg_fix) >= 1);
    assert_eq!(cfg_fix.model_adapters[0].context_window_tokens, 200_000);

    client.save_user_config(cfg2).expect("save diag cfg");
    let _diag = client
        .invoke("DiagnoseModelAdapters", vec![])
        .await
        .expect("diagnose");
    let _fixed = client
        .invoke("ApplyDiagnosticFixes", vec![])
        .await
        .expect("apply fixes");

    let preview = client
        .invoke("PreviewRoutingDecision", vec![json!("diag-1")])
        .await
        .expect("preview routing");
    assert_eq!(preview["candidates"].as_array().unwrap().len(), 1);

    let executors = client
        .invoke("GetDelegationExecutorSnapshots", vec![])
        .await
        .expect("executors");
    assert!(executors.as_array().unwrap().len() >= 5);

    // Unknown method returns clear error
    assert!(client.invoke("NoSuchMethod", vec![]).await.is_err());

    let _ = std::fs::remove_dir_all(&dir);
}
