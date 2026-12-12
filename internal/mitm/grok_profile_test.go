package mitm

import (
	"bytes"
	"compress/gzip"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	ai "cursor/gen/aiserverv1"
	"google.golang.org/protobuf/proto"
)

func TestGrokBuildProfileRoundTrip(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	me := &ai.GetMeResponse{
		AuthId: "test-account", UserId: 12, Email: proto.String("original@example.invalid"),
		FirstName: proto.String("原来"), LastName: proto.String("的名字"), ProfilePictureUrl: proto.String("https://example.invalid/avatar"),
		MembershipType: proto.String("free"), HasIndividualPlan: proto.Bool(false), TeamId: proto.Int32(5),
		IsTeamAdmin: proto.Bool(false), IsEnterpriseUser: proto.Bool(false),
	}
	me.ProtoReflect().SetUnknown([]byte{0xa0, 0x06, 0x01})
	raw, err := proto.Marshal(me)
	if err != nil {
		t.Fatal(err)
	}
	const path = "/aiserver.v1.DashboardService/GetMe"
	for _, encoding := range []string{"", "gzip"} {
		reply := raw
		if encoding != "" {
			var out bytes.Buffer
			g := gzip.NewWriter(&out)
			if _, err = g.Write(raw); err != nil {
				t.Fatal(err)
			}
			if err = g.Close(); err != nil {
				t.Fatal(err)
			}
			reply = out.Bytes()
		}
		cfg := &grokRoutingConfig{mode: "connected"}
		p, err := NewProxyServer("127.0.0.1:0", "http://127.0.0.1:1", "", cfg, nil)
		if err != nil {
			t.Fatal(err)
		}
		p.proxy.Tr.RegisterProtocol("https", windowConfigTransport{t: t, reply: reply, encoding: encoding})
		for _, agent := range []bool{false, true} {
			h := http.Handler(p.proxy)
			if agent {
				h = p.newAgentServer().Handler
			}
			check := func(endpoint, client string, local bool) {
				t.Helper()
				req := httptest.NewRequest("POST", "https://api2.cursor.sh"+endpoint, strings.NewReader("config-query"))
				if agent {
					req.URL.Scheme = ""
					req.URL.Host = ""
				}
				req.Header.Set("X-Cursor-Client-Version", "3.34.14")
				req.Header.Set("X-Cursor-Client-App", client)
				w := httptest.NewRecorder()
				h.ServeHTTP(w, req)
				if w.Code != http.StatusOK {
					t.Fatalf("返回状态 %d", w.Code)
				}
				if !local {
					if !bytes.Equal(w.Body.Bytes(), reply) || w.Header().Get("Content-Encoding") != encoding {
						t.Fatalf("原账号、订阅或非目标客户端响应被改变，路径 %s", endpoint)
					}
					return
				}
				var got ai.GetMeResponse
				if w.Header().Get("Content-Encoding") != "" || proto.Unmarshal(w.Body.Bytes(), &got) != nil || !strings.Contains(got.GetFirstName()+got.GetLastName(), "BYOK") || got.GetProfilePictureUrl() != "" || w.Header().Get("Cache-Control") != "no-store" {
					t.Fatalf("未应用本地显示资料，agent=%t，编码=%s", agent, encoding)
				}
				got.FirstName, got.LastName, got.ProfilePictureUrl = me.FirstName, me.LastName, me.ProfilePictureUrl
				if !proto.Equal(&got, me) {
					t.Fatal("身份标识、邮箱、订阅、团队或未知字段被改写")
				}
			}
			check(path, "glass", false)
			cfg.mode = "profile"
			check(path, "glass", true)
			check(path, "ide", false)
			check(path, "", false)
			check("/aiserver.v1.DashboardService/GetPlanInfo", "glass", false)
			cfg.mode = "connected"
			check(path, "glass", false)
		}
	}
}

func TestGrokBuildProfileNoAccount(t *testing.T) {
	for _, wire := range [][]byte{nil, {0xff}, {0x22, 1, 'a'}} {
		if got := localGrokDisplay(wire); got != nil {
			t.Fatal("未登录或协议不明时不能创建账号")
		}
	}
	for _, status := range []int{http.StatusUnauthorized, http.StatusForbidden, http.StatusServiceUnavailable} {
		r := &http.Response{StatusCode: status, Header: make(http.Header), Body: io.NopCloser(strings.NewReader("account unavailable"))}
		rewriteGrokPayload(r, localGrokDisplay)
		body, _ := io.ReadAll(r.Body)
		if r.StatusCode != status || string(body) != "account unavailable" {
			t.Fatal("原始登录错误必须透传")
		}
	}
}

func TestGrokBuildProfileLoginRoutes(t *testing.T) {
	root := t.TempDir()
	t.Setenv("HOME", root)
	t.Setenv("USERPROFILE", root)
	cfg := &grokRoutingConfig{mode: "profile"}
	p := &ProxyServer{mirrorConfig: cfg}
	// 首次启动时目录可能尚未创建，账号和订阅仍只连接原服务。
	for _, tc := range []struct {
		method, path string
		official     bool
	}{
		{"GET", "/auth/poll", true},
		{"POST", "/oauth/token", true},
		{"POST", "/auth/login_intent", true},
		{"POST", "/auth/logout", true},
		{"GET", "/auth/full_stripe_profile", true},
		{"POST", "/aiserver.v1.DashboardService/GetPlanInfo", true},
		{"POST", "/aiserver.v1.AuthService/GetEmail", true},
		{"POST", "/aiserver.v1.AiService/GetRealtimeVoice", false},
		{"POST", "/aiserver.v1.AiService/AvailableModels", false},
		{"POST", "/aiserver.v1.InferenceService/RunInference", false},
		{"POST", "/aiserver.v1.BackgroundComposerService/ListBackgroundComposers", false},
	} {
		req := httptest.NewRequest(tc.method, "https://api2.cursor.sh"+tc.path, nil)
		req.Header.Set("X-Cursor-Client-App", "glass")
		if ok, change := p.grokOfficialRequest(req); ok != tc.official || change != grokOriginal {
			t.Errorf("本地资料路由错误 %s %s", tc.method, tc.path)
		}
	}
}

func TestGrokBuildProfileLateResponse(t *testing.T) {
	cfg := &grokRoutingConfig{mode: "profile"}
	p := &ProxyServer{mirrorConfig: cfg}
	msg, err := proto.Marshal(&ai.GetMeResponse{UserId: 1, FirstName: proto.String("原账号")})
	if err != nil {
		t.Fatal(err)
	}
	req := httptest.NewRequest("POST", "https://api2.cursor.sh/aiserver.v1.DashboardService/GetMe", nil)
	req.Header.Set("X-Cursor-Client-Type", "glass")
	pass, reply := p.grokOfficialRequest(req)
	if !pass || reply != grokLocalDisplay {
		t.Fatal("独立窗口的资料请求未被识别")
	}
	req.Header.Set("X-Cursor-Client-App", "ide")
	if _, change := p.grokOfficialRequest(req); change != grokOriginal {
		t.Fatal("普通编辑器不应被覆盖")
	}
	cfg.mode = "connected"
	resp := &http.Response{StatusCode: http.StatusOK, Header: http.Header{"Content-Type": []string{"application/proto"}}, Body: io.NopCloser(bytes.NewReader(msg))}
	p.applyGrokReply(resp, reply)
	body, err := io.ReadAll(resp.Body)
	if err != nil || !bytes.Equal(body, msg) {
		t.Fatal("切回原账号后旧请求覆盖了原始显示名")
	}
}
