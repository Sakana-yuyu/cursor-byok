package mitm

import (
	"bytes"
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	rpc "cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/logger"
)

type grokRoutingConfig struct{ mode string }

func (*grokRoutingConfig) MirrorCaptureEnabled(context.Context) bool { return false }
func (*grokRoutingConfig) MirrorCaptureHosts() []string              { return nil }
func (c *grokRoutingConfig) GrokBuildMode() string                   { return c.mode }

func TestGrokBuildOfficialAccountStatus(t *testing.T) {
	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("USERPROFILE", root)
	if err := os.MkdirAll(filepath.Join(root, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	cfg := &grokRoutingConfig{}
	p := &ProxyServer{mirrorConfig: cfg}
	for _, mode := range []string{"native", "compat", "connected", "profile"} {
		cfg.mode = mode
		for _, tc := range []struct {
			method, path string
			allowed      bool
		}{
			{"GET", "/auth/full_stripe_profile", true},
			{"GET", "/auth/poll", true},
			{"POST", "/auth/poll", true},
			{"GET", "/auth/use-mc-auth-sot", true},
			{"POST", "/auth/use-mc-auth-sot", false},
			{"DELETE", "/auth/poll", false},
			{"POST", "/auth/poll/other", false},
			{"POST", "/auth/login_intent", true},
			{"POST", "/auth/logout", true},
			{"POST", "/oauth/token", true},
			{"GET", "/auth/stripe_profile", true},
			{"GET", "/auth/has_valid_payment_method", true},
			{"POST", "/auth/has_valid_payment_method", false},
			{"POST", "/aiserver.v1.DashboardService/GetPlanInfo", true},
			{"POST", "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants", true},
			{"POST", "/aiserver.v1.DashboardService/GetCurrentPeriodUsage", true},
			{"POST", "/aiserver.v1.DashboardService/GetGlassEarlyPreviewEnrollment", true},
			{"POST", "/aiserver.v1.DashboardService/IsOnNewPricing", true},
			{"POST", "/aiserver.v1.DashboardService/GetTokenUsage", false},
			{"POST", "/aiserver.v1.MCPRegistryService/GetKnownServers", mode == "connected"},
			{"POST", "/aiserver.v1.MCPRegistryService/Upload", false},
		} {
			r := httptest.NewRequest(tc.method, "https://api2.cursor.sh"+tc.path, nil)
			if ok, _ := p.grokOfficialRequest(r); ok != tc.allowed {
				t.Errorf("%s %s %s 官方路由=%t", mode, tc.method, tc.path, ok)
			}
		}
	}
}

func TestGrokBuildCompanionRoutes(t *testing.T) {
	logger.Init()
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "local")
	}))
	defer local.Close()
	config := &grokRoutingConfig{mode: "connected"}
	p, err := NewProxyServer("127.0.0.1:0", local.URL, "", config, nil)
	if err != nil {
		t.Fatal(err)
	}
	wire, _ := proto.Marshal(&ai.BootstrapStatsigResponse{Config: `{"feature_gates":{"agent_host_local_loop":{"value":true}}}`})
	p.proxy.Tr.RegisterProtocol("https", windowConfigTransport{t: t, reply: wire})
	check := func(path string, official bool) {
		t.Helper()
		req := httptest.NewRequest(http.MethodPost, "https://api2.cursor.sh"+path, strings.NewReader("config-query"))
		req.Header.Set("X-Cursor-Client-Version", "3.34.14")
		req.Header.Set(HeaderServerUpstreamURL, "internal")
		w := httptest.NewRecorder()
		p.proxy.ServeHTTP(w, req)
		if w.Code != 200 || official && !bytes.Equal(wire, w.Body.Bytes()) || !official && w.Body.String() != "local" {
			t.Errorf("路由与预期不一致 %s %s 官方=%t，状态 %d", config.mode, path, official, w.Code)
		}
	}
	const voice = "/aiserver.v1.AiService/GetRealtimeVoice"
	check(voice, false)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{bootstrapStatsigPath, voice, "/aiserver.v1.AiService/MintRealtimeVoiceSecret", "/aiserver.v1.AiService/StreamStt",
		"/aiserver.v1.AiService/ReportAgentFeedback", "/aiserver.v1.AiService/ReportBug",
		"/aiserver.v1.AiService/CppConfig", "/aiserver.v1.AiService/StreamCpp", "/aiserver.v1.AiService/ClassifyAgentAutoReview", "/aiserver.v1.AiService/EvaluatePromptHook",
		"/agent.v1.AgentService/GetNewChatNudgeLegacyModelPicker", "/agent.v1.AgentService/GetNewChatNudgeParameterizedModelPicker",
		"/aiserver.v1.AiService/RunWebSearch", "/aiserver.v1.AiService/RunWebFetch", "/aiserver.v1.AiService/RunGenerateImage", "/aiserver.v1.AiService/RunGenerateVideo",
		"/aiserver.v1.DashboardService/ListMarketplacePlugins", "/aiserver.v1.DashboardService/ListUserCanvases", "/aiserver.v1.DashboardService/ListGitlabEnterpriseInstances",
		"/aiserver.v1.McpToolService/ListMcpTools", "/aiserver.v1.BackgroundComposerService/ListBackgroundComposers", "/aiserver.v1.BackgroundComposerService/ListEventSubscriptions",
		"/aiserver.v1.RemoteAgentHostPresenceService/ListSharedTargets", "/aiserver.v1.ServerConfigService/GetServerConfig", "/aiserver.v1.InAppAdService/GetNotices", "/scmapi.v0.ScmService/GetPullRequest", "/origin.v1.OriginService/ListHostedRepos", "/oauth/token"} {
		check(path, true)
	}
	for _, path := range []string{"/aiserver.v1.AiService/NameTab", "/aiserver.v1.AiService/AvailableModels", "/aiserver.v1.AiService/GetUsableModels", "/aiserver.v1.AiService/GetDefaultModel",
		"/aiserver.v1.AiService/StreamChat", "/aiserver.v1.AiService/StreamComposer", "/aiserver.v1.InferenceService/RunInference", "/aiserver.v1.InferenceService/Stream", "/aiserver.v1.InferenceService/RunInferenceSSE",
		"/agent.v1.AgentService/Run", "/agent.v1.AgentService/RunSSE", "/agent.v1.AgentService/RunPoll", "/agent.v1.AgentService/UploadConversationBlobs",
		"/aiserver.v1.InferenceService/RecordAgentFollowupClassification", "/aiserver.v1.InferenceService/RecordAgentPostTurnLabeling",
		"/aiserver.v1.AiService/WriteGitBranchName", "/aiserver.v1.AiService/WriteGitCommitMessage", "/aiserver.v1.AiService/NameAgent", "/agent.v1.AgentService/CreateTranscriptOverview",
		"/aiserver.v1.ComposerSuggestionsService/ClassifyDraft", "/agent.v1.AgentService/UploadLocalAgentRunToPromptQuality", "/aiserver.v1.AiService/ReportAiCodeChangeMetrics",
		"/aiserver.v1.AiService/ReportCommitAiAnalytics", "/aiserver.v1.AiService/ReportProcessMetricsV2",
		"/aiserver.v1.AiService/StreamCppLike", "/aiserver.v1.AiService/StreamCpp/StreamChat", "/aiserver.v1.DashboardService/../Secret",
		"/aiserver.v1.BidiService/BidiAppend", "/aiserver.v1.AnalyticsService/IngestConversation", "/aiserver.v1.AnalyticsService/SubmitLogs", "/aiserver.v1.RepositoryService/FastUpdateFile",
		"/aiserver.v1.FileSyncService/FSUploadFile", "/aiserver.v1.UploadService/UploadDocumentation", "/aiserver.v1.FutureService/GetAll"} {
		check(path, false)
	}
	config.mode = "native"
	check(voice, false)
	check("/aiserver.v1.AiService/ReportAgentFeedback", false)
	check("/aiserver.v1.AiService/ReportBug", false)
	check("/aiserver.v1.AiService/StreamCpp", false)
	check(bootstrapStatsigPath, true)
	config.mode = "compat"
	check(voice, false)
	config.mode = "connected"
	for _, tc := range []struct {
		host, path string
		allowed    bool
	}{
		{"gcpp.cursor.sh", "/aiserver.v1.AiService/StreamCpp", true},
		{"gcpp.cursor.sh", "/oauth/token", false},
		{"gcpp.cursor.sh", "/aiserver.v1.InferenceService/RunInference", false},
		{"gcpp.cursor.sh:1234", "/aiserver.v1.AiService/StreamCpp", false},
		{"gcpp.cursor.sh.example", "/aiserver.v1.AiService/CppConfig", false},
	} {
		r := httptest.NewRequest("POST", "https://"+tc.host+tc.path, nil)
		if yes, _ := p.grokOfficialRequest(r); yes != tc.allowed {
			t.Errorf("补全路由 %s%s", tc.host, tc.path)
		}
	}
}

type testGrokTransport func(*http.Request) (*http.Response, error)

func (f testGrokTransport) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

// 使用本机两个独立处理器判定登录请求的去向。旧处理器的 200 不能替代官方的待授权或拒绝状态。
func TestGrokBuildBrowserSignIn(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = io.WriteString(w, "local")
	}))
	defer local.Close()
	cfg := &grokRoutingConfig{mode: "native"}
	p, err := NewProxyServer("127.0.0.1:0", local.URL, "", cfg, nil)
	if err != nil {
		t.Fatal(err)
	}
	const payload = "{\"challenge\":\"test-only\"}"
	// 测试的官方上游只在内存中应答，避免与 Transport 的内置 HTTPS 协议冲突。
	p.proxy.Tr = &http.Transport{Protocols: new(http.Protocols)}
	p.proxy.Tr.Protocols.SetHTTP1(true)
	p.proxy.Tr.RegisterProtocol("https", testGrokTransport(func(r *http.Request) (*http.Response, error) {
		if r.URL.Host != "api2.cursor.sh" || r.Header.Get(HeaderServerUpstreamURL) != "" {
			t.Error("登录目标或内部请求头错误")
		}
		if r.Method == http.MethodPost {
			body, err := io.ReadAll(r.Body)
			if err != nil || string(body) != payload || r.Header.Get("DPoP") != "test-only" {
				t.Error("设备登录请求没有原样到达官方处理器")
			}
		} else if r.URL.Path == "/auth/poll" && r.URL.RawQuery != "uuid=test-only" {
			t.Error("旧版轮询参数丢失")
		}
		return &http.Response{
			StatusCode: http.StatusForbidden, Request: r, Header: make(http.Header),
			Body: io.NopCloser(strings.NewReader("official")),
		}, nil
	}))
	agent := p.newAgentServer().Handler
	// 额外覆盖桌面主进程与代理之间的 HTTP/2 连接，不接触外网。
	srv := httptest.NewUnstartedServer(agent)
	srv.EnableHTTP2 = true
	srv.StartTLS()
	defer srv.Close()
	req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, srv.URL+"/auth/poll", strings.NewReader(payload))
	if err != nil {
		t.Fatal(err)
	}
	req.Host = "api2.cursor.sh"
	req.Header.Set("DPoP", "test-only")
	resp, err := srv.Client().Do(req)
	if err != nil {
		t.Fatal(err)
	}
	reply, err := io.ReadAll(resp.Body)
	resp.Body.Close()
	if err != nil || resp.ProtoMajor != 2 || resp.StatusCode != http.StatusForbidden || string(reply) != "official" {
		t.Errorf("设备登录轮询没有传回官方状态，协议 %s，状态 %d", resp.Proto, resp.StatusCode)
	}
	for _, mode := range []string{"native", "profile", "connected", "compat"} {
		cfg.mode = mode
		for _, tc := range []struct{ method, path string }{
			{"GET", "/auth/use-mc-auth-sot"}, {"POST", "/auth/login_intent"},
			{"POST", "/auth/poll"}, {"GET", "/auth/poll?uuid=test-only"}, {"POST", "/oauth/token"},
		} {
			for _, viaAgent := range []bool{false, true} {
				var body io.Reader
				if tc.method == "POST" {
					body = strings.NewReader(payload)
				}
				r := httptest.NewRequest(tc.method, "https://api2.cursor.sh"+tc.path, body)
				r.Header.Set("X-Cursor-Client-Type", "glass")
				r.Header.Set("DPoP", "test-only")
				r.Header.Set(HeaderServerUpstreamURL, "internal")
				h := http.Handler(p.proxy)
				if viaAgent {
					r.URL.Scheme, r.URL.Host = "", ""
					h = agent
				}
				w := httptest.NewRecorder()
				h.ServeHTTP(w, r)
				if w.Code != http.StatusForbidden || w.Body.String() != "official" {
					t.Errorf("%s %s %s agent=%t 返回 %d，期望官方 403", mode, tc.method, tc.path, viaAgent, w.Code)
				}
			}
		}
	}
}

func TestGrokBuildCompanionStreams(t *testing.T) {
	logger.Init()
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	p, err := NewProxyServer("127.0.0.1:0", "http://127.0.0.1:1", "", &grokRoutingConfig{mode: "connected"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	upstream := httptest.NewUnstartedServer(connect.NewBidiStreamHandler(rpc.AiServiceStreamSttProcedure, func(ctx context.Context, flow *connect.BidiStream[ai.SttClientMessage, ai.SttServerMessage]) error {
		if flow.RequestHeader().Get(HeaderServerUpstreamURL) != "" || flow.RequestHeader().Get("Authorization") != "Bearer native-session" {
			t.Error("官方鉴权头未保留或内部路由头泄漏")
		}
		first, err := flow.Receive()
		if err != nil {
			return err
		}
		if first.GetConfig().GetLanguage() != "zh" {
			t.Error("会话消息未传递")
		}
		if err := flow.Send(&ai.SttServerMessage{SessionStarted: true}); err != nil {
			return err
		}
		stop, err := flow.Receive()
		if err != nil {
			return err
		}
		if stop.GetControl().GetType() != ai.SttControl_TYPE_STOP {
			t.Error("停止未收到")
		}
		return flow.Send(&ai.SttServerMessage{IsFinal: true, Text: "本机模拟"})
	}))
	upstream.EnableHTTP2 = true
	upstream.StartTLS()
	defer upstream.Close()
	peer, _ := url.Parse(upstream.URL)
	p.proxy.Tr.RegisterProtocol("https", testGrokTransport(func(r *http.Request) (*http.Response, error) {
		if r.URL.Host != "api2.cursor.sh" {
			t.Error("原始目标已更改")
		}
		clone := r.Clone(r.Context())
		clone.URL.Host = peer.Host
		return upstream.Client().Transport.RoundTrip(clone)
	}))
	srv := httptest.NewUnstartedServer(p.newAgentServer().Handler)
	srv.EnableHTTP2 = true
	srv.StartTLS()
	defer srv.Close()
	transport := srv.Client().Transport
	client := &http.Client{Transport: testGrokTransport(func(r *http.Request) (*http.Response, error) {
		clone := r.Clone(r.Context())
		clone.Host = "api2.cursor.sh"
		return transport.RoundTrip(clone)
	})}
	ctx, cancel := context.WithTimeout(t.Context(), 4*time.Second)
	defer cancel()
	stt := rpc.NewAiServiceClient(client, srv.URL).StreamStt(ctx)
	defer stt.CloseRequest()
	defer stt.CloseResponse()
	stt.RequestHeader().Set("Authorization", "Bearer native-session")
	stt.RequestHeader().Set(HeaderServerUpstreamURL, "local-only")
	if err := stt.Send(&ai.SttClientMessage{Payload: &ai.SttClientMessage_Config{Config: &ai.SttConfig{Language: proto.String("zh")}}}); err != nil {
		t.Fatal(err)
	}
	first, err := stt.Receive()
	if err != nil || !first.GetSessionStarted() {
		t.Fatalf("双向流没有立即回传已开始 %v", err)
	}
	if err := stt.Send(&ai.SttClientMessage{Payload: &ai.SttClientMessage_Control{Control: &ai.SttControl{Type: ai.SttControl_TYPE_STOP}}}); err != nil {
		t.Fatal(err)
	}
	last, err := stt.Receive()
	if err != nil || last.GetText() != "本机模拟" || !last.GetIsFinal() {
		t.Fatalf("缺少结束消息 %v", err)
	}
	if _, err := stt.Receive(); !errors.Is(err, io.EOF) {
		t.Fatalf("双向流没有正常收口 %v", err)
	}
}
