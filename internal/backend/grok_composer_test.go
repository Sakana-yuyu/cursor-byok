package backend

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	ai "cursor/gen/aiserverv1"
	"cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/backend/server/config"
	runtimecfg "cursor/internal/runtime"
)

func TestGrokBuildComposerSelection(t *testing.T) {
	const a = "25424313-51f8-4b13-892e-e2d7822ccfa6"
	const b = "e8ac228c-7f84-4a34-85c0-b62b9cdbda2a"
	calls := make(chan string, 16)
	httpClient, mgr := grokProxyWithConfig(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Model  string
			Effort string `json:"reasoning_effort"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Error(err)
		}
		if body.Effort == "high" {
			body.Model += "/high"
		}
		calls <- body.Model
		nativeResponse(w)
	}), "primary", func(c *config.Config) {
		c.Routing.GrokBuildMode, c.Routing.GrokBuildModelID, c.Routing.GrokBuildChatPicker = "connected", "first", true
		c.ModelAdapters[0].ID = "disabled"
		c.ModelAdapters[1].ID = "first"
		next := c.ModelAdapters[1]
		next.ID, next.ModelID, next.DisplayName = "second", "alternate", "备用"
		next.ReasoningEffort = "xhigh"
		c.ModelAdapters = append(c.ModelAdapters, next)
	})
	assertMenu := func(chat, want string) {
		t.Helper()
		menu := mgr.GrokBuildMenu(chat)
		raw, _ := json.Marshal(menu)
		if !menu.Enabled || len(menu.Models) != 2 || menu.CurrentID() != want || strings.Contains(string(raw), "test-only-credential") || strings.Contains(string(raw), "127.0.0.1") || strings.Contains(string(raw), "disabled-model") {
			t.Fatal("按钮选中项、渠道过滤或脱敏异常")
		}
	}
	client := aiserverv1connect.NewInferenceServiceClient(httpClient, grokTestAPI)
	ask := func(chat, model, text, want string) {
		t.Helper()
		req := nativeQuestion()
		req.ConversationId, req.ModelId = proto.String(chat), proto.String(model)
		req.Messages[1] = nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER, text)
		stream, err := client.Stream(t.Context(), connect.NewRequest(req))
		if err != nil {
			t.Fatal(err)
		}
		defer stream.Close()
		for stream.Receive() {
		}
		if err = stream.Err(); err != nil {
			t.Fatal(err)
		}
		if want == "" {
			if len(calls) != 0 {
				t.Fatal("选模产生了推理请求")
			}
			return
		}
		if len(calls) != 1 {
			t.Fatalf("期待一次本地请求，得到 %d 次", len(calls))
		}
		if got := <-calls; got != want {
			t.Fatalf("期望模型或档位 %s，实际 %s", want, got)
		}
	}
	assertMenu(a, "first")
	account := mgr.GrokBuildMenu("")
	if err := mgr.SetGrokBuildChatModel(account.Scope(a), "second"); err != nil {
		t.Fatal(err)
	}
	assertMenu(a, "second")
	assertMenu(b, "first")
	if len(calls) != 0 {
		t.Fatal("点击选模不应发送推理请求")
	}
	ask(a, "grok-4.6", "你好", "alternate")
	ask(b, "grok-4.6", "你好", "primary")
	ask(a, "first", "原生菜单已选有效渠道", "primary")
	ask(a, "grok-4.6", "选模型 默认", "")
	assertMenu(a, "first")
	ask(b, "grok-4.6", "选模型", "")
	ask(b, "grok-4.6", "选模型 2", "")
	assertMenu(b, "second")
	if err := mgr.SetGrokBuildChatModel(account.Scope(b), ""); err != nil {
		t.Fatal(err)
	}
	assertMenu(b, "first")
	for _, id := range []string{"disabled", "missing"} {
		if mgr.SetGrokBuildChatModel(account.Scope(a), id) == nil {
			t.Fatal("允许选择停用或已删除的渠道")
		}
	}
	if mgr.SetGrokBuildChatModel(account.Scope(""), "second") == nil {
		t.Fatal("会话标识缺失时不得修改默认渠道")
	}
	if _, err := mgr.SetGrokBuildDefaultModel(t.Context(), account.Profile, "second"); err != nil {
		t.Fatal(err)
	}
	assertMenu(a, "second")
	if err := mgr.SetGrokBuildChatModel(account.Scope(a), "first"); err != nil {
		t.Fatal(err)
	}
	assertMenu(a, "first")
	ask(a, "grok-4.6", "继续", "primary")
	ask(b, "grok-4.6", "继续", "alternate")
	cfg := mgr.Current()
	if cfg.Routing.GrokBuildModelID != "second" || cfg.Routing.GrokBuildMode != "connected" || !cfg.Routing.GrokBuildChatPicker {
		t.Fatal("对话选择影响了全局配置")
	}
	cfg.Routing.GrokBuildProfile = "local"
	cfg.Routing.GrokBuildLocalModelID = "first"
	if _, err := mgr.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	assertMenu(b, "first")
	ask(b, "grok-4.6", "选模型 2", "")
	assertMenu(b, "first")
	ask(b, "grok-4.6", "按本地默认模型回答", "primary")
	ask(b, "second", "原生下拉框选择优先", "alternate")
	local := mgr.GrokBuildMenu(a)
	if err := mgr.SetGrokBuildChatModel(local.Scope(a), "second"); err != nil {
		t.Fatal(err)
	}
	ask(a, "grok-4.6", "使用本地会话覆盖", "alternate")
	if err := mgr.SetGrokBuildChatChoice(local.Scope(a), runtimecfg.GrokBuildChoice{ID: "second", Effort: "high"}); err != nil {
		t.Fatal(err)
	}
	ask(a, "grok-4.6", "切换本地推理档位", "alternate/high")
	ask(a, "first", "同一对话下仍让原生模型优先", "primary")
	cfg.Routing.GrokBuildProfile = "account"
	if _, err := mgr.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	assertMenu(a, "first")
	assertMenu(b, "second")
	ask(a, "grok-4.6", "切回原账号后沿用先前会话", "primary")
	ask(b, "grok-4.6", "切回原账号后恢复默认", "alternate")
	cfg.Routing.Mode = "upstream"
	if _, err := mgr.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	if mgr.GrokBuildMenu(a).Enabled || mgr.SetGrokBuildChatModel(account.Scope(a), "second") == nil {
		t.Fatal("直连时仍可改动本地模型")
	}
	if _, err := mgr.SetGrokBuildDefaultModel(t.Context(), account.Profile, "first"); err == nil {
		t.Fatal("菜单打开后切换到直连时仍修改了默认渠道")
	}
}
