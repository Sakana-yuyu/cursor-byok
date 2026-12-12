package backend

import (
	"bytes"
	"fmt"
	"net/http"
	"strings"
	"sync/atomic"
	"testing"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	"cursor/gen/agentv1/agentv1connect"
	ai "cursor/gen/aiserverv1"
	"cursor/gen/aiserverv1/aiserverv1connect"
)

func TestGrokBuildLocalBranchName(t *testing.T) {
	var calls atomic.Int32
	client := grokTestProxy(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Header.Get("Authorization") != "Bearer test-only-credential" {
			t.Error("错误的渠道鉴权")
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"fix/compare-files\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	server := aiserverv1connect.NewAiServiceClient(client, grokTestAPI)
	r, err := server.WriteGitBranchName(t.Context(), connect.NewRequest(&ai.WriteGitBranchNameRequest{Diffs: "test-only-blank-diff"}))
	if err != nil || r.Msg.GetBranchName() != "fix/compare-files" || calls.Load() != 1 {
		t.Fatalf("分支名路由错误 %v，调用次数 %d", err, calls.Load())
	}
	if _, err := server.WriteGitBranchName(t.Context(), connect.NewRequest(&ai.WriteGitBranchNameRequest{})); connect.CodeOf(err) != connect.CodeInvalidArgument || !strings.Contains(err.Error(), "缺少生成内容") {
		t.Fatalf("客户端应看到原始的参数错误 %v", err)
	}
	if _, err := server.WriteGitCommitMessage(t.Context(), connect.NewRequest(&ai.WriteGitCommitMessageRequest{})); connect.CodeOf(err) != connect.CodeInvalidArgument || !strings.Contains(err.Error(), "diffs are required") {
		t.Fatalf("提交文案的错误不应被提前发送的 200 覆盖 %v", err)
	}
	if calls.Load() != 1 {
		t.Error("空请求不应调用供应商")
	}
}

func TestGrokBuildAgentUtilities(t *testing.T) {
	var calls atomic.Int32
	client := grokTestProxy(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); nativeResponse(w) }))
	model := grokCatalog(t, client, true).Models[0].Name
	for _, prefix := range []string{"/aiserver.v1.AiService", "/agent.v1.AgentService"} {
		t.Run(prefix, func(t *testing.T) {
			list, err := connect.NewClient[agentv1.GetUsableModelsRequest, agentv1.GetUsableModelsResponse](client, grokTestAPI+prefix+"/GetUsableModels").CallUnary(t.Context(), connect.NewRequest(&agentv1.GetUsableModelsRequest{}))
			if err != nil {
				t.Fatal(err)
			}
			raw, _ := proto.Marshal(list.Msg)
			if len(list.Msg.Models) != 1 || list.Msg.Models[0].ModelId != model || list.Msg.Models[0].Credentials != nil || bytes.Contains(raw, []byte("test-only-credential")) {
				t.Fatal("本地列表和界面不一致，或含有渠道凭据")
			}
			def, err := connect.NewClient[agentv1.GetDefaultModelForCliRequest, agentv1.GetDefaultModelForCliResponse](client, grokTestAPI+prefix+"/GetDefaultModelForCli").CallUnary(t.Context(), connect.NewRequest(&agentv1.GetDefaultModelForCliRequest{}))
			if err != nil || !proto.Equal(def.Msg.Model, list.Msg.Models[0]) {
				t.Fatalf("默认模型与可用列表不符 %v", err)
			}
		})
	}
	agent := agentv1connect.NewAgentServiceClient(client, grokTestAPI)
	warm := connect.NewClient[agentv1.WarmUpRequest, agentv1.WarmUpResponse](client, grokTestAPI+"/agent.v1.AgentService/WarmUp")
	if _, err := warm.CallUnary(t.Context(), connect.NewRequest(&agentv1.WarmUpRequest{})); err != nil {
		t.Fatal(err)
	}
	intents, err := agent.GetAllowedModelIntents(t.Context(), connect.NewRequest(&agentv1.GetAllowedModelIntentsRequest{}))
	if err != nil || len(intents.Msg.ModelIntents) != 1 || intents.Msg.ModelIntents[0] != model {
		t.Fatalf("本地可选模型不符 %v", err)
	}
	report, err := agent.GetPromptContextUsage(t.Context(), connect.NewRequest(&agentv1.GetPromptContextUsageRequest{SelfContained: true, RootPromptMessagesJson: [][]byte{
		[]byte(`{"role":"system","content":"系统提示词"}`),
		[]byte(`{"role":"user","content":[{"type":"text","text":"你好"}]}`),
		[]byte(`{"role":"assistant","content":[{"type":"tool-call","toolName":"Read","args":{"path":"a.txt"}}]}`),
		[]byte(`{"role":"tool","content":[{"type":"tool-result","toolName":"Read","result":"ok"}]}`),
		bytes.Repeat([]byte{0x7f}, 32),
	}}))
	if err != nil {
		t.Fatal(err)
	}
	tree := report.Msg.Tree
	if tree.GetSchemaVersion() != 2 || report.Msg.UnavailableBlobCount != 1 {
		t.Fatal("上下文版本或不可用计数错误")
	}
	var text strings.Builder
	for _, n := range tree.Nodes {
		if n.ContentAvailable {
			if n.CharacterCount == 0 || n.EstimatedTokens == 0 {
				t.Fatal("上下文统计为空")
			}
			text.WriteString(n.GetInlineContent())
		}
	}
	for _, key := range []string{"系统提示词", "你好", "a.txt", "ok"} {
		if !strings.Contains(text.String(), key) {
			t.Fatalf("缺少上下文 %q", key)
		}
	}
	if calls.Load() != 0 {
		t.Fatal("查看模型和上下文统计不应调用模型")
	}
	title, err := agent.NameAgent(t.Context(), connect.NewRequest(&agentv1.NameAgentRequest{UserMessage: "请为这个项目命名"}))
	if err != nil || title.Msg.Name != "已完成" || calls.Load() != 1 {
		t.Fatalf("无法使用本地项目命名 %v", err)
	}
}

func TestGrokBuildDraftStaysLocal(t *testing.T) {
	var calls atomic.Int32
	client := grokTestProxy(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); w.WriteHeader(500) }))
	draft := aiserverv1connect.NewComposerSuggestionsServiceClient(client, grokTestAPI)
	request := &ai.ClassifyDraftRequest{Draft: "继续修复消息重试，查看 GitHub 的问题", Candidates: []*ai.ComposerDraftCandidate{
		{Id: "a", Kind: "project", Text: "消息重试"},
		{Id: "b", Kind: "chat", Text: "修复消息重试"},
		{Id: "c", Kind: "connector", Text: "Github (仓库协作)"},
		{Id: "d", Kind: "connector", Text: "邮件收件箱"},
		{Id: "e", Kind: "icon", Text: ""},
	}}
	reply, err := draft.ClassifyDraft(t.Context(), connect.NewRequest(request))
	if err != nil {
		t.Fatal(err)
	}
	if len(reply.Msg.Scores) != 5 || reply.Msg.Scope < 1.2 || reply.Msg.Scope > 2 || reply.Msg.Model == "" {
		t.Fatal("未返回本地候选分数和范围")
	}
	for i, score := range reply.Msg.Scores {
		c := request.Candidates[i]
		if score.Kind != c.Kind || score.Id != c.Id || score.Probability > 1 || score.Probability < 0 || i < 3 && score.Probability < 0.6 || i >= 3 && score.Probability != 0 {
			t.Errorf("候选 %d 匹配错误 %v", i, score)
		}
	}
	request.Draft = "   "
	blank, err := draft.ClassifyDraft(t.Context(), connect.NewRequest(request))
	if err != nil || blank.Msg.Scope != 0 || calls.Load() != 0 {
		t.Errorf("空草稿应留在本机并返回零分 %v", err)
	}
}

func TestGrokBuildNativeUserRules(t *testing.T) {
	var calls atomic.Int32
	h := grokTestProxy(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); nativeResponse(w) }))
	rules := aiserverv1connect.NewAiServiceClient(h, grokTestAPI)
	inference := aiserverv1connect.NewInferenceServiceClient(h, grokTestAPI)
	check := func(want string) {
		t.Helper()
		s := inference.RunInference(t.Context())
		defer s.CloseResponse()
		defer s.CloseRequest()
		if err := s.Send(nativeFirst("test-model")); err != nil {
			t.Fatal(err)
		}
		m, err := s.Receive()
		if err != nil {
			t.Fatal(err)
		}
		ready := m.GetRunReady()
		flags := ready.GetPromptModelMetadata().GetFeatureFlags()
		if flags["outputNotificationLimit"].GetNumberValue() != 1000 || flags["disableBackgroundTaskFollowUp"] == nil || flags["disableBackgroundTaskFollowUp"].GetBoolValue() {
			t.Error("终端输出限制或后台任务回传状态错误")
		}
		for _, capability := range []string{"useClientSideSubagent", "enableExploreSubagent", "enableDebugSubagent", "enableAwaitForSubagents", "subagentSupportInterrupt", "enableBackgroundTaskProgress", "nalLoopDetection"} {
			if !flags[capability].GetBoolValue() {
				t.Errorf("缺少本地运行能力 %s", capability)
			}
		}
		if want == "" {
			if len(ready.NonFileRules) != 0 {
				t.Error("规则删除后仍然存在")
			}
		} else if len(ready.NonFileRules) != 1 {
			t.Errorf("原生规则数量错误 %d", len(ready.NonFileRules))
		} else {
			r := ready.NonFileRules[0]
			if r.Content != want || r.Source != agentv1.CursorRuleSource_CURSOR_RULE_SOURCE_USER || !r.GetIsSavedUserRule() || r.FullPath == "" || strings.ContainsAny(r.FullPath, "\\/:") {
				t.Errorf("原生规则字段映射不正确 %v", r)
			}
		}
		if err := s.Send(nativeFinish()); err != nil {
			t.Fatal(err)
		}
	}
	msg, err := rules.KnowledgeBaseAdd(t.Context(), connect.NewRequest(&ai.KnowledgeBaseAddRequest{Knowledge: "校验规则 A"}))
	if err != nil || !msg.Msg.Success {
		t.Fatalf("添加规则失败 %v", err)
	}
	check("校验规则 A")
	updated, err := rules.KnowledgeBaseUpdate(t.Context(), connect.NewRequest(&ai.KnowledgeBaseUpdateRequest{Id: msg.Msg.Id, Knowledge: "校验规则 B"}))
	if err != nil || !updated.Msg.Success {
		t.Fatalf("修改规则失败 %v", err)
	}
	check("校验规则 B")
	removed, err := rules.KnowledgeBaseRemove(t.Context(), connect.NewRequest(&ai.KnowledgeBaseRemoveRequest{Id: msg.Msg.Id}))
	if err != nil || !removed.Msg.Success {
		t.Fatalf("删除规则失败 %v", err)
	}
	check("")
	if calls.Load() != 0 {
		t.Fatal("管理规则不应产生真实模型调用")
	}
}
