package mitm

import (
	"bytes"
	"compress/gzip"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"cursor/gen/aiserverv1"
	"cursor/internal/logger"

	"google.golang.org/protobuf/proto"
)

// 测试传输只在内存中返回界面配置，任何请求都不会发往真实服务。
type windowConfigTransport struct {
	t        *testing.T
	reply    []byte
	encoding string
}

func (tr windowConfigTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	body, err := io.ReadAll(req.Body)
	if err != nil || string(body) != "config-query" || req.URL.Host != "api2.cursor.sh" ||
		req.Header.Get("X-Cursor-Client-Version") != "3.34.14" || req.Header.Get(HeaderServerUpstreamURL) != "" {
		tr.t.Error("转发时改变了界面请求或携带了内部地址")
	}
	headers := make(http.Header)
	headers.Set("Content-Type", "application/proto")
	if tr.encoding != "" {
		headers.Set("Content-Encoding", tr.encoding)
	}
	return &http.Response{
		StatusCode: http.StatusOK, Header: headers, Request: req,
		Body: io.NopCloser(bytes.NewReader(tr.reply)),
	}, nil
}

func TestGrokBuildKeepsNativeWindowConfig(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, "local-backend")
	}))
	defer local.Close()
	proxy, err := NewProxyServer("127.0.0.1:0", local.URL, "", nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	proxy.proxy.Tr.RegisterProtocol("https", windowConfigTransport{t: t, reply: []byte("native-window-config")})
	check := func(path, want string) {
		t.Helper()
		req := httptest.NewRequest(http.MethodPost, "https://api2.cursor.sh"+path, strings.NewReader("config-query"))
		req.Header.Set("X-Cursor-Client-Version", "3.34.14")
		req.Header.Set(HeaderServerUpstreamURL, "internal")
		w := httptest.NewRecorder()
		proxy.proxy.ServeHTTP(w, req)
		if w.Code != http.StatusOK || w.Body.String() != want {
			t.Errorf("%s 返回 %d %q，期望 %s", path, w.Code, w.Body.String(), want)
		}
	}
	const bootstrap = "/aiserver.v1.AnalyticsService/BootstrapStatsig"
	check(bootstrap, "local-backend")
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	check(bootstrap, "native-window-config")
	check("/aiserver.v1.AnalyticsService/GetFirstWindowStatsigDecision", "native-window-config")
	check("/aiserver.v1.DashboardService/GetMe", "native-window-config")
	check("/aiserver.v1.DashboardService/GetUserPrivacyMode", "native-window-config")
	check("/aiserver.v1.AuthService/GetEmail", "native-window-config")
	check("/aiserver.v1.DashboardService/SetUserPrivacyMode", "local-backend")
	check("/aiserver.v1.AnalyticsService/TrackEvents", "local-backend")
	check("/aiserver.v1.AiService/AvailableModels", "local-backend")
	check("/agent.v1.AgentService/RunSSE", "local-backend")
	check("/aiserver.v1.BidiService/BidiAppend", "local-backend")
}

func TestGrokBuildUsesBackendLoopWithoutChangingWindow(t *testing.T) {
	logger.Init()
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct{ key, encoding string }{
		{"1967931573", "gzip"}, {"agent_host_local_loop", ""}, {"1ju43v6", ""},
	} {
		t.Run(tc.key, func(t *testing.T) {
			cfg := `{"feature_gates":{"` + tc.key + `":{"value":true,"rule_id":"original"},"molten_agents_window":{"value":true}},"other":9007199254740993}`
			wire, err := proto.Marshal(&aiserverv1.BootstrapStatsigResponse{Config: cfg, GeneratedAtMs: 1234})
			if err != nil {
				t.Fatal(err)
			}
			if tc.encoding == "gzip" {
				var buf bytes.Buffer
				z := gzip.NewWriter(&buf)
				if _, err := z.Write(wire); err != nil {
					t.Fatal(err)
				}
				if err := z.Close(); err != nil {
					t.Fatal(err)
				}
				wire = buf.Bytes()
			}
			proxy, err := NewProxyServer("127.0.0.1:0", "http://127.0.0.1:1", "", &grokRoutingConfig{mode: "compat"}, nil)
			if err != nil {
				t.Fatal(err)
			}
			proxy.proxy.Tr.RegisterProtocol("https", windowConfigTransport{t: t, reply: wire, encoding: tc.encoding})
			req := httptest.NewRequest(http.MethodPost, "https://api2.cursor.sh/aiserver.v1.AnalyticsService/BootstrapStatsig", strings.NewReader("config-query"))
			req.Header.Set("X-Cursor-Client-Version", "3.34.14")
			w := httptest.NewRecorder()
			proxy.proxy.ServeHTTP(w, req)
			if w.Code != 200 || w.Header().Get("Content-Encoding") != "" {
				t.Fatalf("启动配置 HTTP 响应无效，状态 %d，压缩 %q", w.Code, w.Header().Get("Content-Encoding"))
			}
			got := new(aiserverv1.BootstrapStatsigResponse)
			if err := proto.Unmarshal(w.Body.Bytes(), got); err != nil {
				t.Fatal(err)
			}
			var data struct {
				FeatureGates map[string]struct {
					Value *bool
					Rule  string `json:"rule_id"`
				} `json:"feature_gates"`
				Other int64
			}
			if err := json.Unmarshal([]byte(got.Config), &data); err != nil {
				t.Fatal(err)
			}
			loop, window := data.FeatureGates[tc.key], data.FeatureGates["molten_agents_window"]
			if loop.Value == nil || *loop.Value {
				t.Error("新版客户端仍会选择尚未接入的 RunInference")
			}
			if window.Value == nil || !*window.Value || loop.Rule != "original" || data.Other != 9007199254740993 || got.GeneratedAtMs != 1234 {
				t.Error("窗口或其他无关配置发生改变")
			}
		})
	}
}
