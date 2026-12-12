package backend

import (
	"context"
	"encoding/json"
	"net/http"
	"strings"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	ai "cursor/gen/aiserverv1"
	"cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/backend/server/config"
)

func TestGrokBuildChatPicker(t *testing.T) {
	calls := make(chan string, 16)
	httpClient, manager := grokProxyWithConfig(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Model    string
			Messages json.RawMessage
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Error(err)
		}
		if strings.Contains(string(body.Messages), "备用模型") || strings.Contains(string(body.Messages), "本地选模") {
			t.Error("选模列表被带入了上游请求")
		}
		calls <- body.Model
		nativeResponse(w)
	}), "primary-model", func(c *config.Config) {
		c.Routing.GrokBuildMode, c.Routing.GrokBuildModelID, c.Routing.GrokBuildChatPicker = "connected", "first", true
		c.ModelAdapters[1].ID = "first"
		next := c.ModelAdapters[1]
		next.ID, next.ModelID, next.DisplayName = "second", "alternate-model", "备用模型"
		c.ModelAdapters = append(c.ModelAdapters, next)
	})
	client := aiserverv1connect.NewInferenceServiceClient(httpClient, grokTestAPI)
	ask := func(conversation, model, text, wantModel string) string {
		t.Helper()
		req := nativeQuestion()
		req.ConversationId, req.ModelId = proto.String(conversation), proto.String(model)
		req.Messages[1] = nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER, text)
		s, err := client.Stream(t.Context(), connect.NewRequest(req))
		if err != nil {
			t.Fatal(err)
		}
		defer s.Close()
		var answer strings.Builder
		for s.Receive() {
			answer.WriteString(s.Msg().GetTextPart().GetText())
		}
		if err := s.Err(); err != nil {
			t.Fatal(err)
		}
		if wantModel == "" {
			if len(calls) != 0 || answer.Len() == 0 {
				t.Fatalf("选模指令应由本地处理，供应商调用次数 %d", len(calls))
			}
		} else if len(calls) != 1 || <-calls != wantModel || answer.String() != "已完成" {
			t.Fatalf("对话 %s 未使用 %s", conversation, wantModel)
		}
		return answer.String()
	}
	ask("native", "second", "正常问题", "alternate-model")
	list := ask("a", "official-locked", "<user_query>选模型</user_query>", "")
	if !strings.Contains(list, "备用模型") || !strings.Contains(list, "选模型 2") || strings.Contains(list, "test-only-credential") || strings.Contains(list, "disabled-model") {
		t.Fatalf("选模列表不完整或包含敏感信息")
	}
	ask("a", "official-locked", "选模型 99", "")
	ask("a", "official-locked", "选模型 2", "")
	ask("a", "official-locked", "继续", "alternate-model")
	ask("b", "official-locked", "解释如何选模型", "primary-model")
	ask("a", "official-locked", "选模型 默认", "")
	ask("a", "official-locked", "继续", "primary-model")

	// 新版窗口把工作区提示和实际问题拆成多个文本块，下一轮还会带回上一次的本地菜单。
	invoke := func(req *ai.InferenceStreamRequest) string {
		t.Helper()
		s := client.RunInference(t.Context())
		defer s.CloseRequest()
		defer s.CloseResponse()
		start := nativeFirst("official-locked")
		start.GetRunRequest().Prewarm = true
		if err := s.Send(start); err != nil {
			t.Fatal(err)
		}
		if ready, err := s.Receive(); err != nil || ready.GetRunReady() == nil {
			t.Fatalf("预热握手未完成 %v", err)
		}
		if err := s.Send(nativeInvoke("pick", req)); err != nil {
			t.Fatal(err)
		}
		var answer strings.Builder
		for {
			m, err := s.Receive()
			if err != nil {
				t.Fatal(err)
			}
			if end := m.GetInvocationEnd(); end != nil {
				if end.GetError() != nil {
					t.Fatal("对话选模未正常结束")
				}
				break
			}
			answer.WriteString(m.GetInvocationResponse().GetResponse().GetTextPart().GetText())
		}
		if err := s.Send(nativeFinish()); err != nil {
			t.Fatal(err)
		}
		return answer.String()
	}
	user := ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER
	assistant := ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_ASSISTANT
	req := nativeQuestion()
	req.Messages[1].Content = &ai.InferenceCoreMessage_Parts{Parts: &ai.InferenceContentParts{Parts: []*ai.InferenceContentPart{
		{Part: &ai.InferenceContentPart_Text{Text: &ai.InferenceTextPart{Text: "<user_info>上下文</user_info>"}}},
		{Part: &ai.InferenceContentPart_Text{Text: &ai.InferenceTextPart{Text: "<user_query>选模型</user_query>"}}},
	}}}
	menu := invoke(req)
	if !strings.Contains(menu, "备用模型") || len(calls) != 0 {
		t.Fatal("双向推理未在本地返回选模列表")
	}
	req.Messages = append(req.Messages, nativeText(assistant, menu), nativeText(user, "选模型 2"))
	confirm := invoke(req)
	if !strings.Contains(confirm, "备用模型") || len(calls) != 0 {
		t.Fatal("双向推理未在本地确认选择")
	}
	req.Messages = append(req.Messages, nativeText(assistant, confirm), nativeText(user, "继续"))
	if invoke(req) != "已完成" || len(calls) != 1 || <-calls != "alternate-model" {
		t.Fatal("双向推理下一轮未切换到新选的模型")
	}

	ask("a", "official-locked", "选模型", "")
	cfg := manager.Current()
	cfg.ModelAdapters[2].Disabled = true
	if _, err := manager.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	if reply := ask("a", "official-locked", "选模型 2", ""); !strings.Contains(reply, "重新发送") {
		t.Fatal("列表已更新，不能再使用旧编号")
	}
	if reply := ask("grok-native-test", "official-locked", "继续", ""); !strings.Contains(reply, "未发送") {
		t.Fatal("渠道停用后不能静默改用其他渠道")
	}
	if reply := ask("grok-native-test", "official-locked", "选模型", ""); strings.Contains(reply, "备用模型") || !strings.Contains(reply, "选模型 1") {
		t.Fatal("渠道停用后应允许重新选择")
	}
	ask("grok-native-test", "official-locked", "选模型 1", "")
	ask("grok-native-test", "official-locked", "继续", "primary-model")
	cfg.Routing.GrokBuildChatPicker = false
	if _, err := manager.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	ask("a", "second", "选模型", "primary-model")
}

func TestGrokBuildChatPickerCompat(t *testing.T) {
	client := grokProxyWithModel(t, true, http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		t.Error("兼容模式的菜单请求不应送往上游")
		nativeResponse(w)
	}), "first", func(cfg *config.Config) {
		cfg.Routing.GrokBuildMode, cfg.Routing.GrokBuildModelID, cfg.Routing.GrokBuildChatPicker = "compat", "local-first", true
		cfg.ModelAdapters[1].ID = "local-first"
	})
	ctx, cancel := context.WithTimeout(t.Context(), 12*time.Second)
	defer cancel()
	s := connect.NewClient[agentv1.AgentClientMessage, agentv1.AgentServerMessage](client, grokTestAPI+"/agent.v1.AgentService/Run").CallBidiStream(ctx)
	s.RequestHeader().Set("X-Request-Id", "picker-compat")
	defer s.CloseResponse()
	defer s.CloseRequest()
	action := &agentv1.UserMessageAction{
		UserMessage:    &agentv1.UserMessage{Text: "选模型", MessageId: "menu", Mode: agentv1.AgentMode_AGENT_MODE_AGENT},
		RequestContext: &agentv1.RequestContext{EnvInfoComplete: proto.Bool(true), Env: &agentv1.RequestContextEnv{WorkspacePaths: []string{t.TempDir()}}},
	}
	if err := s.Send(&agentv1.AgentClientMessage{Message: &agentv1.AgentClientMessage_RunRequest{RunRequest: &agentv1.AgentRunRequest{
		ConversationId: proto.String("picker-compat-chat"), RunId: proto.String("picker-compat"), RequestedModel: &agentv1.RequestedModel{ModelId: "client-default"},
		Action: &agentv1.ConversationAction{Action: &agentv1.ConversationAction_UserMessageAction{UserMessageAction: action}},
	}}}); err != nil {
		t.Fatal(err)
	}
	var answer strings.Builder
	for {
		msg, err := s.Receive()
		if err != nil {
			t.Fatal(err)
		}
		if kv := msg.GetKvServerMessage(); kv.GetSetBlobArgs() != nil {
			reply := &agentv1.KvClientMessage{Id: kv.Id, Message: &agentv1.KvClientMessage_SetBlobResult{SetBlobResult: &agentv1.SetBlobResult{}}}
			if err := s.Send(&agentv1.AgentClientMessage{Message: &agentv1.AgentClientMessage_KvClientMessage{KvClientMessage: reply}}); err != nil {
				t.Fatal(err)
			}
		}
		update := msg.GetInteractionUpdate()
		answer.WriteString(update.GetTextDelta().GetText())
		if update.GetTurnEnded() != nil {
			break
		}
	}
	if !strings.Contains(answer.String(), "选模型 1") || !strings.Contains(answer.String(), "测试模型") {
		t.Fatal("兼容模式未返回本地选模列表")
	}
}
