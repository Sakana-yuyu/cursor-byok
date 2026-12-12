package backend

import (
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/internal/backend/server"
	"cursor/internal/backend/server/upstream"
	"cursor/internal/logger"
	"cursor/internal/promptinject"
)

type tabProbe struct{ requests int }

func (p *tabProbe) Do(r *http.Request) (*http.Response, error) {
	p.requests++
	return &http.Response{StatusCode: 200, Status: "200 OK", Header: make(http.Header), Body: io.NopCloser(strings.NewReader("legacy")), Request: r}, nil
}

func TestGrokBuildNoLegacyUploads(t *testing.T) {
	logger.Init()
	root := t.TempDir()
	t.Setenv("USERPROFILE", root)
	t.Setenv("HOME", root)
	probe := &tabProbe{}
	deps := upstream.Dependencies{HTTPClient: probe}
	run := func(path string, option server.Option) *httptest.ResponseRecorder {
		t.Helper()
		r := httptest.NewRequest("POST", path, strings.NewReader(""))
		r.Header.Set("Content-Type", "application/proto")
		w := httptest.NewRecorder()
		server.New(option).ServeHTTP(w, r)
		return w
	}
	const stream = "/aiserver.v1.AiService/StreamCpp"
	run(stream, tabServerProcedure(stream, "stream", server.ConnectStream(), deps))
	if probe.requests != 1 {
		t.Fatalf("旧版补全路由已变更，转发次数 %d", probe.requests)
	}
	probe.requests = 0
	if err := os.MkdirAll(filepath.Join(root, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		path string
		code int
	}{
		{"/aiserver.v1.AiService/CppConfig", 200},
		{"/aiserver.v1.AiService/ReportAiCodeChangeMetrics", 200},
		{"/aiserver.v1.CppService/RecordCppFate", 200},
		{"/aiserver.v1.FileSyncService/FSIsEnabledForUser", 200},
		{"/aiserver.v1.FileSyncService/FSConfig", 200},
		{"/aiserver.v1.FileSyncService/FSUploadFile", 403},
		{"/aiserver.v1.FileSyncService/FSSyncFile", 403},
		{stream, 403},
	} {
		route := server.ConnectUnary()
		if tc.path == stream {
			route = server.ConnectStream()
		}
		w := run(tc.path, tabServerProcedure(tc.path, "tab", route, deps))
		if w.Code != tc.code || probe.requests != 0 {
			t.Errorf("不应回落到旧版补全 %s status=%d requests=%d", tc.path, w.Code, probe.requests)
		}
		if tc.code == 200 && w.Header().Get("Content-Type") != "application/proto" {
			t.Errorf("响应类型错误 %s", tc.path)
		}
		if strings.HasSuffix(tc.path, "/CppConfig") {
			var cfg ai.CppConfigResponse
			if proto.Unmarshal(w.Body.Bytes(), &cfg) != nil || cfg.IsOn == nil || cfg.GetIsOn() {
				t.Error("未显式禁用旧补全")
			}
		} else if strings.HasSuffix(tc.path, "/FSIsEnabledForUser") {
			var cfg ai.FSIsEnabledForUserResponse
			if proto.Unmarshal(w.Body.Bytes(), &cfg) != nil || cfg.Enabled {
				t.Error("不应开启文件同步")
			}
		}
	}
	const commit = "/aiserver.v1.AiService/WriteGitCommitMessage"
	local := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(204) })
	w := run(commit, writeGitCommitMessageDispatchProcedure(commit, "commit", server.ConnectUnary(), local, func() string { return promptinject.CommitSourceCursor }, nil, deps))
	if w.Code != http.StatusUnauthorized || probe.requests != 0 {
		t.Errorf("未登录官方账号时不能把提交内容回落到其他服务，状态 %d", w.Code)
	}
	run(commit, writeGitCommitMessageDispatchProcedure(commit, "commit", server.ConnectUnary(), local, func() string { return promptinject.CommitSourceLeokun }, nil, deps))
	if probe.requests != 1 {
		t.Errorf("保留用户显式选择的提交来源，转发次数应为 1，得到 %d", probe.requests)
	}
}
