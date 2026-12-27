use cursor_client::ClientService;
use serde_json::json;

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
    cfg.backend_listen_addr = backend_port.to_string();
    cfg.proxy_listen_addr = busy.local_addr().unwrap().to_string();
    client.save_user_config(cfg).unwrap();
    assert!(client.start_proxy().await.is_err());
    assert!(!client.get_state().backend_running);
    assert!(!client.get_state().proxy_running);
    drop(TcpListener::bind(backend_port).unwrap());
    drop(busy);
    for _ in 0..2 {
        let (a, b) = tokio::join!(client.start_proxy(), client.start_proxy());
        assert!(a.unwrap().service_running && b.unwrap().service_running);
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
