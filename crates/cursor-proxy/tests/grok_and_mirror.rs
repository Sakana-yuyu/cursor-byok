use std::sync::Arc;

use cursor_proxy::grok::{
    BOOTSTRAP_STATSIG_PATH, GrokRouteDecision, decide_grok_route, is_grok_relay_host,
};
use cursor_proxy::mirror::{MirrorPolicy, MirrorRecorder};
use http::{HeaderMap, HeaderValue};

struct TestPolicy {
    enabled: bool,
    hosts: Vec<String>,
}

impl MirrorPolicy for TestPolicy {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn hosts(&self) -> Vec<String> {
        self.hosts.clone()
    }
}

#[test]
fn mirror_recorder_redacts_secrets_and_writes_jsonl() {
    let dir = std::env::temp_dir().join(format!("cursor-proxy-mirror-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let recorder = MirrorRecorder::new(
        &dir,
        Arc::new(TestPolicy {
            enabled: true,
            hosts: vec!["api.openai.com".into(), "api2.cursor.sh".into()],
        }),
    );

    assert!(recorder.should_capture_host("api.openai.com:443"));
    assert!(recorder.should_capture_host("API2.CURSOR.SH"));
    assert!(!recorder.should_capture_host("example.com"));

    let mut req_headers = HeaderMap::new();
    req_headers.insert(
        "authorization",
        HeaderValue::from_static("Bearer secret-token"),
    );
    req_headers.insert("x-api-key", HeaderValue::from_static("sk-123"));
    req_headers.insert("content-type", HeaderValue::from_static("application/json"));

    let resp_headers = HeaderMap::new();
    recorder
        .record(
            "POST",
            "https://api.openai.com/v1/chat/completions",
            "api.openai.com:443",
            200,
            &req_headers,
            &resp_headers,
            br#"{"model":"gpt-5"}"#,
            br#"{"ok":true}"#,
        )
        .expect("record");

    let status = recorder.status();
    assert_eq!(status.captured_count, 1);
    let raw = std::fs::read_to_string(recorder.raw_log_path()).expect("read raw jsonl");
    assert!(raw.contains("[redacted]"));
    assert!(!raw.contains("secret-token"));
    assert!(!raw.contains("sk-123"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn grok_routing_keeps_account_and_bootstrap_official() {
    assert!(is_grok_relay_host("api2.cursor.sh:443"));
    assert!(is_grok_relay_host("api.x.ai"));
    assert!(!is_grok_relay_host("example.com"));

    assert_eq!(
        decide_grok_route(true, "profile", BOOTSTRAP_STATSIG_PATH),
        GrokRouteDecision::OfficialUpstream
    );
    assert_eq!(
        decide_grok_route(true, "native", "/agent.v1.AgentService/RunSSE"),
        GrokRouteDecision::LocalBackend
    );
    for mode in ["profile", "native", "compat", "connected"] {
        for path in [
            "/auth/poll",
            "/oauth/token",
            "/aiserver.v1.AnalyticsService/GetFirstWindowStatsigDecision",
            "/aiserver.v1.AuthService/GetEmail",
            "/aiserver.v1.DashboardService/GetMe",
        ] {
            assert_eq!(
                decide_grok_route(true, mode, path),
                GrokRouteDecision::OfficialUpstream
            );
        }
        assert_eq!(
            decide_grok_route(true, mode, "/aiserver.v1.BidiService/BidiAppend"),
            GrokRouteDecision::LocalBackend
        );
        assert_eq!(
            decide_grok_route(false, mode, "/agent.v1.AgentService/RunSSE"),
            GrokRouteDecision::OfficialUpstream
        );
    }
    assert_eq!(
        decide_grok_route(true, "local", "/agent.v1.AgentService/RunSSE"),
        GrokRouteDecision::LocalBackend
    );

    assert_eq!(
        decide_grok_route(true, "connected", "/aiserver.v1.HealthService/Check"),
        GrokRouteDecision::OfficialUpstream
    );
    assert_eq!(
        decide_grok_route(true, "native", "/aiserver.v1.HealthService/Check"),
        GrokRouteDecision::LocalBackend
    );
}
