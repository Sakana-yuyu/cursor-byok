package mitm

import (
	"net/http"
	"strings"

	"cursor/internal/cursor"
)

type grokModeProvider interface{ GrokBuildMode() string }

func (s *ProxyServer) grokBuildMode() string {
	s.mirrorMu.RLock()
	config := s.mirrorConfig
	s.mirrorMu.RUnlock()
	if p, ok := config.(grokModeProvider); ok {
		return p.GrokBuildMode()
	}
	return "native"
}

// 登录界面与远程隧道使用客户端自己的 TLS，会话凭据和隧道内容均不在助手中解密。
func grokDirectHost(host, mode string) bool {
	h := strings.TrimSuffix(strings.ToLower(host), ":443")
	if h == "authenticator.cursor.sh" || h == "prod.authentication.cursor.sh" {
		return mode == "profile" || cursor.HasGrokBuildProfile()
	}
	return mode == "connected" && (h == "tunnel.cursor.sh" || strings.HasSuffix(h, ".tunnel.cursor.sh")) && cursor.HasGrokBuildProfile()
}

func grokAPIHost(host string) bool {
	switch strings.TrimSuffix(strings.ToLower(host), ":443") {
	case "api2.cursor.sh", "api2direct.cursor.sh", "api3.cursor.sh", "api4.cursor.sh", "api5.cursor.sh", "agent.api5.cursor.sh", "gcpp.cursor.sh":
		return true
	}
	return false
}

// 只转发客户端原本发往官方的请求。不能根据自定义请求头拼接上游地址，也不将本地渠道凭据带到官方。
func (s *ProxyServer) grokOfficialRequest(r *http.Request) (bool, grokReply) {
	if r.URL.Scheme != "https" || r.URL.User != nil || r.URL.RawPath != "" || !grokAPIHost(r.URL.Host) || !strings.EqualFold(r.Host, r.URL.Host) {
		return false, grokOriginal
	}
	mode := s.grokBuildMode()
	if mode != "profile" && !cursor.HasGrokBuildProfile() {
		return false, grokOriginal
	}
	if strings.EqualFold(strings.TrimSuffix(r.URL.Host, ":443"), "gcpp.cursor.sh") {
		return mode == "connected" && r.Method == http.MethodPost && grokCompletion(r.URL.Path), grokOriginal
	}
	// 基础账号、订阅与权限查询始终使用客户端自己的真实账号，避免混用旧版离线资料。
	if r.Method == http.MethodGet {
		switch r.URL.Path {
		case "/auth/use-mc-auth-sot", "/auth/poll", "/auth/full_stripe_profile", "/auth/stripe_profile", "/auth/has_valid_payment_method":
			return true, grokOriginal
		}
	}
	if r.Method == http.MethodPost {
		switch r.URL.Path {
		// 设备绑定的浏览器登录使用 POST 轮询，普通网页登录仍会用 GET。
		case "/oauth/token", "/auth/login_intent", "/auth/poll", "/auth/logout":
			return true, grokOriginal
		case bootstrapStatsigPath:
			if mode == "compat" {
				return true, grokCompatLoop
			}
			return true, grokOriginal
		case "/aiserver.v1.DashboardService/GetMe":
			if mode == "profile" && cursor.IsGrokBuildClient(r.Header) {
				return true, grokLocalDisplay
			}
			return true, grokOriginal
		case "/aiserver.v1.AnalyticsService/GetFirstWindowStatsigDecision",
			"/aiserver.v1.DashboardService/GetUserPrivacyMode", "/aiserver.v1.AuthService/GetEmail",
			"/aiserver.v1.DashboardService/GetPlanInfo", "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
			"/aiserver.v1.DashboardService/GetCurrentPeriodUsage", "/aiserver.v1.DashboardService/IsOnNewPricing",
			"/aiserver.v1.DashboardService/GetGlassEarlyPreviewEnrollment":
			return true, grokOriginal
		}
	}
	if mode != "connected" {
		return false, grokOriginal
	}
	return grokCompanion(r.Method, r.URL.Path), grokOriginal
}

func grokCompletion(path string) bool {
	switch path {
	case "/aiserver.v1.AiService/CppConfig", "/aiserver.v1.AiService/StreamCpp",
		"/aiserver.v1.AiService/CppEditHistoryStatus", "/aiserver.v1.AiService/CppAppend",
		"/aiserver.v1.AiService/CppEditHistoryAppend", "/aiserver.v1.AiService/StreamNextCursorPrediction",
		"/aiserver.v1.AiService/GetCppEditClassification", "/aiserver.v1.AiService/RefreshTabContext",
		"/aiserver.v1.CppService/AvailableModels":
		return true
	}
	return false
}

func grokCompanion(method, path string) bool {
	if method != http.MethodPost {
		return false
	}
	if path == "/api/apps-gate/authorize" || grokCompletion(path) {
		return true
	}
	full, ok := strings.CutPrefix(path, "/")
	if !ok {
		return false
	}
	service, rpc, ok := strings.Cut(full, "/")
	if !ok || rpc == "" || rpc[0] < 'A' || rpc[0] > 'Z' {
		return false
	}
	for _, c := range rpc {
		if !(c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9') {
			return false
		}
	}
	switch service {
	case "aiserver.v1.DashboardService":
		return rpc != "GetTokenUsage"
	case "aiserver.v1.ServerConfigService", "aiserver.v1.AuthService",
		"aiserver.v1.BackgroundComposerService", "aiserver.v1.McpToolService", "aiserver.v1.AgentStoreService",
		"aiserver.v1.AppPublishService", "aiserver.v1.RemoteAgentHostPresenceService", "aiserver.v1.OnboardingChecklistService",
		"aiserver.v1.GrokBotService", "aiserver.v1.BugbotService", "aiserver.v1.HealthService",
		"origin.v1.OriginService", "scmapi.v0.ScmService", "cursor_files.v1.CursorFilesService",
		"agent.v1.AgentHostNetworkService", "agent.v1.AgentHostMemoryService":
		return true
	case "aiserver.v1.InAppAdService":
		return rpc == "GetNotices"
	case "aiserver.v1.MCPRegistryService":
		return rpc == "GetKnownServers"
	case "agent.v1.AgentService":
		switch rpc {
		case "ListLocalSubscriptionTools", "CallLocalSubscriptionTool", "StreamLocalAgentMailbox", "GetSignedUrlForAttachedMedia",
			"GetNewChatNudgeLegacyModelPicker", "GetNewChatNudgeParameterizedModelPicker":
			return true
		}
	case "aiserver.v1.AiService":
		// 该服务同时承载聊天、模型目录、语音、媒体与搜索，必须逐方法区分。
		switch rpc {
		case "GetServerConfig", "ServerTime", "HealthCheck", "PrivacyCheck", "GetUserInfo", "CheckFeatureStatus", "CheckFeaturesStatus",
			"CheckFeatureStatusUnauthenticated", "CheckNumberConfig", "CheckNumberConfigUnauthenticated", "CheckNumberConfigs", "GetUserInstructions",
			"GetRealtimeVoice", "SetRealtimeVoice", "SetVoiceChatEnabled", "MintRealtimeVoiceSecret", "TranscribeAudio", "TextToSpeech",
			"StreamStt", "StreamSttSSE", "StreamSttPoll", "ReportRealtimeVoiceFeedback",
			"RunWebSearch", "RunWebFetch", "RunXSearch", "RunGenerateImage", "RunGenerateVideo", "RunDescribeImage",
			"GetCloudSetupBlockers", "GetBackgroundComposerFeedbackLink", "InferBackgroundComposerScripts",
			"ClassifyAgentAutoReview", "EvaluatePromptHook", "ReportAgentFeedback", "ReportBug",
			"GetEditorBugbotAutoRunStatus", "CheckBugBotPrice", "GetSuggestedBugBotIterations", "StreamBugBot", "StreamBugBotAgentic", "StreamBugBotAgenticSSE", "StreamBugBotAgenticPoll":
			return true
		}
	}
	return false
}
