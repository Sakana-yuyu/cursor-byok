package forwarder

import (
	"context"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	"cursor/gen/agentv1/agentv1connect"
	ai "cursor/gen/aiserverv1"
	"cursor/gen/aiserverv1/aiserverv1connect"
	modeladapter "cursor/internal/backend/agent/model"
	legacyruntime "cursor/internal/runtime"
)

type grokHelperResolver struct {
	nilResolver
	id string
}

func (r grokHelperResolver) GrokBuildModelID() string { return r.id }
func (r grokHelperResolver) DescribeModel(id string) (*legacyruntime.ResolvedChannel, error) {
	if id != "chosen" {
		return nil, legacyruntime.ErrChannelNotAvailable
	}
	return &legacyruntime.ResolvedChannel{ID: id, Model: "selected", Provider: "openai", Source: legacyruntime.ModelSourceThirdParty}, nil
}

type grokEffortResolver struct{ grokHelperResolver }

func (r grokEffortResolver) GrokBuildMenu(string) legacyruntime.GrokBuildMenu {
	return legacyruntime.GrokBuildMenu{
		Enabled: true, Profile: "local", OverrideID: "chosen", OverrideEffort: "high",
		Models: []legacyruntime.GrokBuildModel{{ID: "chosen", Effort: "medium", Efforts: []string{"low", "medium", "high"}}},
	}
}
func (r grokEffortResolver) SetGrokBuildChatModel(legacyruntime.GrokBuildScope, string) error {
	return nil
}

func TestGrokBuildNativeEffortWins(t *testing.T) {
	service := &Service{resolver: grokEffortResolver{}}
	for _, tc := range []struct {
		request, effort string
		pinned          bool
	}{{"grok-4.6", "high", true}, {"chosen", "low", false}} {
		req := &ai.InferenceRequestedModel{ModelId: tc.request, Parameters: []*ai.InferenceModelParameterValue{{Id: "thinking_effort", Value: "low"}}}
		model, err := service.chatInferenceModel(t.Context(), req, "chat")
		if err != nil || model.effort != tc.effort || model.pinned != tc.pinned || model.requested.GetModelId() != "chosen" || len(model.requested.GetParameters()) != 1 || model.requested.GetParameters()[0].GetValue() != tc.effort {
			t.Fatalf("原生和本地菜单的参数优先级异常 %s %s %v", tc.request, model.effort, err)
		}
	}
}

func TestGrokBuildSubagentParameters(t *testing.T) {
	service := &Service{resolver: grokHelperResolver{}}
	request := &ai.InferenceRequestedModel{ModelId: "chosen", MaxMode: true,
		Parameters: []*ai.InferenceModelParameterValue{{Id: "thinking_effort", Value: "high"}, {Id: "context", Value: "64000"}}}
	run := &ai.RunInferenceRunRequest{
		RequestedModel: &ai.InferenceRequestedModel{ModelId: "chosen"},
		SubagentModelOverrides: []*ai.RunInferenceSubagentModelOverride{
			{SubagentType: "explore", Selection: &ai.RunInferenceSubagentModelOverride_Model{Model: request}},
			{SubagentType: "review", Selection: &ai.RunInferenceSubagentModelOverride_Inherit{Inherit: true}},
		},
	}
	m, err := service.runInferenceModel(t.Context(), run)
	if err != nil {
		t.Fatal(err)
	}
	for agent, expected := range map[string]*ai.InferenceRequestedModel{"explore": request, "review": run.RequestedModel} {
		got, err := m.invocationSelection(&ai.InferenceStreamRequest{SubagentType: proto.String(agent)}, run)
		if err != nil || !proto.Equal(got, expected) {
			t.Errorf("%s 的模型参数或档位丢失 %v %v", agent, got, err)
		}
	}
}

func TestGrokBuildBoundAuxiliaryRequests(t *testing.T) {
	var calls atomic.Int32
	service := &Service{resolver: grokHelperResolver{id: "chosen"}, provider: nameTabProviderFunc(func(_ context.Context, req ProviderRequest, sink func(modeladapter.ModelEvent) error) error {
		calls.Add(1)
		if req.ModelID != "chosen" || len(req.Tools) != 0 || len(req.Messages) != 2 || req.MaxTokens <= 0 || req.MaxTokens > 1024 {
			t.Error("辅助任务未沿用绑定，或请求包含无用工具")
		}
		output := "测试标题"
		if strings.Contains(req.Messages[1].Content, "demo-change") {
			output = "feature/Support Test!\nignore this"
		}
		if strings.Contains(req.Messages[1].Content, "demo-chat") {
			output = "简介内容"
		}
		return sink(modeladapter.ModelEvent{Kind: modeladapter.ModelEventKindTextDelta, Text: output})
	})}
	server := httptest.NewServer(newAIHandler(service))
	defer server.Close()
	client := aiserverv1connect.NewAiServiceClient(server.Client(), server.URL)
	agent := agentv1connect.NewAgentServiceClient(server.Client(), server.URL)
	name, err := agent.NameAgent(t.Context(), connect.NewRequest(&agentv1.NameAgentRequest{UserMessage: "标题"}))
	if err != nil || name.Msg.Name != "测试标题" {
		t.Errorf("智能体标题 %v", err)
	}
	alias, err := client.NameAgent(t.Context(), connect.NewRequest(&ai.NameAgentRequest{UserMessage: "标题"}))
	if err != nil || alias.Msg.Name != "测试标题" {
		t.Errorf("标题别名 %v", err)
	}
	branch, err := client.WriteGitBranchName(t.Context(), connect.NewRequest(&ai.WriteGitBranchNameRequest{Diffs: "demo-change"}))
	if err != nil || branch.Msg.BranchName != "feature/support-test" {
		t.Errorf("本地 Git 分支名 %v", err)
	}
	summary, err := agent.CreateTranscriptOverview(t.Context(), connect.NewRequest(&agentv1.CreateTranscriptOverviewRequest{FormattedConversation: "demo-chat"}))
	if err != nil || summary.Msg.Overview != "简介内容" {
		t.Errorf("会话概览 %v", err)
	}
	if _, err := client.WriteGitBranchName(t.Context(), connect.NewRequest(&ai.WriteGitBranchNameRequest{})); connect.CodeOf(err) != connect.CodeInvalidArgument {
		t.Errorf("空分支请求 %v", err)
	}
	if _, err := agent.CreateTranscriptOverview(t.Context(), connect.NewRequest(&agentv1.CreateTranscriptOverviewRequest{})); connect.CodeOf(err) != connect.CodeInvalidArgument {
		t.Errorf("空会话 %v", err)
	}
	if calls.Load() != 4 {
		t.Fatalf("调用数错误 %d", calls.Load())
	}
}
