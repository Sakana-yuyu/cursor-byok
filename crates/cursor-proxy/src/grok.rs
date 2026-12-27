//! Grok Build 对话与官方账号服务的路由。

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";

/// Returns whether a hostname belongs to Grok Build's API relay.
pub fn is_grok_relay_host(host: &str) -> bool {
    let normalized = crate::mirror::normalize_host(host);
    normalized.ends_with(".cursor.sh") || normalized == "api.x.ai" || normalized.ends_with(".x.ai")
}

/// Classifies how a Grok Build request should be routed based on mode & path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrokRouteDecision {
    /// Forward to local BYOK backend.
    LocalBackend,
    /// Pass through to official upstream untouched.
    OfficialUpstream,
}

pub fn decide_grok_route(routes_locally: bool, grok_mode: &str, path: &str) -> GrokRouteDecision {
    if !routes_locally {
        return GrokRouteDecision::OfficialUpstream;
    }
    // 登录、账号和订阅必须由客户端请求的官方服务处理。本地模式仅决定推理去向。
    if path.starts_with("/auth/")
        || path.starts_with("/oauth/")
        || path.starts_with("/aiserver.v1.AuthService/")
        || path.starts_with("/aiserver.v1.DashboardService/")
        || path == BOOTSTRAP_STATSIG_PATH
        || path == "/aiserver.v1.AnalyticsService/GetFirstWindowStatsigDecision"
    {
        return GrokRouteDecision::OfficialUpstream;
    }
    // UI 的 native 表示本地模型。只有用户选中 connected 才发送可选的官方配套请求。
    if grok_mode == "connected"
        && [
            "/aiserver.v1.BackgroundComposerService/",
            "/aiserver.v1.AgentStoreService/",
            "/aiserver.v1.RemoteAgentHostPresenceService/",
            "/aiserver.v1.OnboardingChecklistService/",
            "/aiserver.v1.ServerConfigService/",
            "/aiserver.v1.BugbotService/",
            "/aiserver.v1.GrokBotService/",
            "/aiserver.v1.HealthService/",
        ]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return GrokRouteDecision::OfficialUpstream;
    }
    GrokRouteDecision::LocalBackend
}
