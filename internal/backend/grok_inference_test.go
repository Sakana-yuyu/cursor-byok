package backend

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/types/known/structpb"

	ai "cursor/gen/aiserverv1"
	"cursor/gen/aiserverv1/aiserverv1connect"
	"cursor/internal/backend/server/config"
)

func nativeFirst(model string) *ai.RunInferenceClientMessage {
	return &ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_RunRequest{RunRequest: &ai.RunInferenceRunRequest{
		ConversationId: "grok-native-test", AgentMode: proto.String("agent"),
		RequestedModel: &ai.InferenceRequestedModel{ModelId: model, Parameters: []*ai.InferenceModelParameterValue{{Id: "thinking_effort", Value: "high"}}},
	}}}
}

func nativeInvoke(id string, req *ai.InferenceStreamRequest) *ai.RunInferenceClientMessage {
	return &ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_InvokeModel{InvokeModel: &ai.RunInferenceInvokeModel{InvocationId: id, Request: req}}}
}

func nativeFinish() *ai.RunInferenceClientMessage {
	return &ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_FinishRun{FinishRun: &ai.RunInferenceFinishRun{TurnCompleted: proto.Bool(true)}}}
}

func nativeText(role ai.InferenceMessageRole, value string) *ai.InferenceCoreMessage {
	return &ai.InferenceCoreMessage{Role: role, Content: &ai.InferenceCoreMessage_Text{Text: value}}
}

func nativeQuestion() *ai.InferenceStreamRequest {
	return &ai.InferenceStreamRequest{Messages: []*ai.InferenceCoreMessage{
		nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_SYSTEM, "本地测试"),
		nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER, "读取文件"),
	}}
}

func nativeResponse(w http.ResponseWriter) {
	w.Header().Set("Content-Type", "text/event-stream")
	fmt.Fprint(w, `data: {"choices":[{"index":0,"delta":{"content":"已"},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"content":"完成"},"finish_reason":"stop"}],"usage":{"prompt_tokens":91,"completion_tokens":7,"total_tokens":98}}

data: [DONE]

`)
}

func nativeModelClient(t *testing.T, provider http.Handler) (aiserverv1connect.InferenceServiceClient, string) {
	t.Helper()
	client := grokTestProxy(t, true, provider)
	model := grokCatalog(t, client, true).Models[0].Name
	return aiserverv1connect.NewInferenceServiceClient(client, grokTestAPI), model
}

func TestGrokBuildNativeLocalLabels(t *testing.T) {
	var calls atomic.Int32
	client, _ := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1) }))
	messages := []*ai.InferenceCoreMessage{nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER, "测试本地统计，不发送也不保存")}
	if _, err := client.RecordAgentFollowupClassification(t.Context(), connect.NewRequest(&ai.AgentFollowupCategorizationRequest{RequestId: "next", ReplyingToRequestId: "prior", Messages: messages})); err != nil {
		t.Error(err)
	}
	if _, err := client.RecordAgentPostTurnLabeling(t.Context(), connect.NewRequest(&ai.AgentPostTurnLabelingRequest{RequestId: "next", Messages: messages})); err != nil {
		t.Error(err)
	}
	if calls.Load() != 0 {
		t.Fatal("轮次统计不能调用供应商")
	}
}

func TestGrokBuildNativePrewarmSwitch(t *testing.T) {
	t.Run("固定渠道", func(t *testing.T) { checkGrokBuildWarmSwitch(t, false) })
	t.Run("输入框选模", func(t *testing.T) { checkGrokBuildWarmSwitch(t, true) })
}

func checkGrokBuildWarmSwitch(t *testing.T, chat bool) {
	t.Helper()
	var calls atomic.Int32
	httpClient, manager := grokProxyWithConfig(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Model string `json:"model"`
		}
		if json.NewDecoder(r.Body).Decode(&req) != nil || req.Model != "chosen-after-warmup" {
			t.Error("调用了预热时的旧渠道，或在同一轮工具回传时切换了模型")
		}
		calls.Add(1)
		nativeResponse(w)
	}), "old", func(c *config.Config) {
		c.ModelAdapters[1].ID = "first"
		other := c.ModelAdapters[1]
		other.ID, other.ModelID, other.DisplayName = "second", "chosen-after-warmup", "新模型"
		c.ModelAdapters = append(c.ModelAdapters, other)
		c.Routing.GrokBuildMode = "connected"
		c.Routing.GrokBuildModelID = "first"
		c.Routing.GrokBuildChatPicker = chat
	})
	setSelection := func(id string) {
		t.Helper()
		if chat {
			if err := manager.SetGrokBuildChatModel(manager.GrokBuildMenu("").Scope("grok-native-test"), id); err != nil {
				t.Fatal(err)
			}
			return
		}
		cfg := manager.Current()
		cfg.Routing.GrokBuildModelID = id
		if _, err := manager.Save(t.Context(), cfg); err != nil {
			t.Fatal(err)
		}
	}
	s := aiserverv1connect.NewInferenceServiceClient(httpClient, grokTestAPI).RunInference(t.Context())
	defer s.CloseRequest()
	defer s.CloseResponse()
	start := nativeFirst("client-default")
	start.GetRunRequest().Prewarm = true
	if err := s.Send(start); err != nil {
		t.Fatal(err)
	}
	m, err := s.Receive()
	if err != nil || m.GetRunReady().GetResolvedModel().GetModelId() != "first" || calls.Load() != 0 {
		t.Fatalf("预热握手失败 %v", err)
	}
	for idx, id := range []string{"second", "first"} {
		setSelection(id)
		req := nativeQuestion()
		req.RequestedModel = &ai.InferenceRequestedModel{ModelId: "first"}
		if err := s.Send(nativeInvoke(fmt.Sprintf("i-%d", idx), req)); err != nil {
			t.Fatal(err)
		}
		for {
			m, err := s.Receive()
			if err != nil {
				t.Fatal(err)
			}
			if end := m.GetInvocationEnd(); end != nil {
				if end.Error != nil {
					t.Fatal("模型切换后调用异常")
				}
				break
			}
		}
	}
	if calls.Load() != 2 {
		t.Fatal("模型切换额外消耗了上游请求")
	}
	if err := s.Send(nativeFinish()); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Receive(); !errors.Is(err, io.EOF) {
		t.Fatalf("轮次结束时未正常关闭 %v", err)
	}
}

func TestGrokBuildNativeInference(t *testing.T) {
	var calls atomic.Int32
	client, model := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		pass := calls.Add(1)
		body, err := io.ReadAll(r.Body)
		if bytes.Contains(body, []byte("test-only-event-content")) {
			t.Error("运行事件被传给了供应商")
		}
		if err != nil || r.URL.Path != "/v1/chat/completions" || r.Header.Get("Authorization") != "Bearer test-only-credential" || !bytes.Contains(body, []byte("test-model")) || !bytes.Contains(body, []byte("本地测试")) || !bytes.Contains(body, []byte("读取文件")) || !bytes.Contains(body, []byte("ReadFile")) || bytes.Contains(body, []byte("private-client-header")) {
			t.Error("原生推理请求未正确映射到本地模型")
			w.WriteHeader(400)
			return
		}
		if pass == 1 {
			w.Header().Set("Content-Type", "text/event-stream")
			fmt.Fprint(w, `data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_file","type":"function","function":{"name":"ReadFile","arguments":"{\"path\":\"file.txt\"}"}}]},"finish_reason":"tool_calls"}]}

data: [DONE]

`)
			return
		}
		if !bytes.Contains(body, []byte("tool-contents")) || !bytes.Contains(body, []byte("call_file")) {
			t.Error("原生工具调用结果未回传")
		}
		nativeResponse(w)
	}))
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	stream := client.RunInference(ctx)
	defer stream.CloseResponse()
	defer stream.CloseRequest()
	stream.RequestHeader().Set("Authorization", "Bearer private-client-header")
	send := func(msg *ai.RunInferenceClientMessage) {
		t.Helper()
		if err := stream.Send(msg); err != nil {
			t.Fatal(err)
		}
	}
	receive := func() *ai.RunInferenceServerMessage {
		t.Helper()
		for {
			resp, err := stream.Receive()
			if err != nil {
				t.Fatal(err)
			}
			b, _ := proto.Marshal(resp)
			if bytes.Contains(b, []byte("test-only-credential")) {
				t.Fatal("供应商凭据泄漏")
			}
			if resp.GetHeartbeat() == nil {
				return resp
			}
		}
	}
	send(nativeFirst(model))
	ready := receive().GetRunReady()
	if ready.GetResolvedModel().GetModelId() != model || ready.GetPromptModelMetadata().GetReasoningEffort() != "high" || ready.GetPromptModelMetadata().GetAgentTokenLimit() <= 0 || calls.Load() != 0 {
		t.Fatal("握手必须返回实际模型和思考档位，且不得调用供应商")
	}
	if ready.GetRoutedModelDisplayName() != "test-model" || ready.GetPromptModelMetadata().GetFeatureFlags()["dynamicToolProfile"].GetStringValue() != "all-static" || !ready.GetAcceptsAgentEvents() {
		t.Errorf("握手应报告实际模型、明确工具布局和本地事件接收能力")
	}
	send(&ai.RunInferenceClientMessage{AppendSeq: 1, Message: &ai.RunInferenceClientMessage_AgentEvent{AgentEvent: &ai.RunInferenceAgentEvent{
		MethodName: "local-test", OptionsJson: "test-only-event-content",
	}}})
	send(&ai.RunInferenceClientMessage{AppendSeq: 2, Message: &ai.RunInferenceClientMessage_ClientHeartbeat{ClientHeartbeat: &ai.RunInferenceClientHeartbeat{}}})
	if msg, err := stream.Receive(); err != nil || msg.GetHeartbeat().GetClientSeqAcked() != 2 || calls.Load() != 0 || strings.Contains(msg.String(), "test-only-event-content") {
		t.Fatalf("运行事件不应触发模型、回显内容或影响心跳 %v", err)
	}
	args, _ := structpb.NewStruct(map[string]any{"type": "object", "properties": map[string]any{"path": map[string]any{"type": "string"}}})
	req := nativeQuestion()
	req.Tools = []*ai.InferenceAgentTool{{Name: "ReadFile", Description: "读文件", Parameters: args}}
	for _, id := range []string{"first", "second"} {
		send(nativeInvoke(id, req))
		var text strings.Builder
		var final bool
		var callID string
		var history *ai.InferenceResponseInfo
		var usage *ai.InferenceUsageInfo
		for {
			msg := receive()
			if end := msg.GetInvocationEnd(); end != nil {
				if end.InvocationId != id || end.Error != nil {
					t.Fatalf("调用结束失败 %v", end)
				}
				break
			}
			part := msg.GetInvocationResponse()
			if part.GetInvocationId() != id || part.Response == nil {
				t.Fatal("响应标识错误")
			}
			switch v := part.Response.Response.(type) {
			case *ai.InferenceStreamResponse_TextPart:
				if v.TextPart.IsFinal {
					final = true
				} else {
					text.WriteString(v.TextPart.Text)
				}
			case *ai.InferenceStreamResponse_ToolCallPart:
				if v.ToolCallPart.IsComplete {
					if callID != "" || !strings.HasSuffix(v.ToolCallPart.ToolCallId, "call_file") || v.ToolCallPart.ToolName != "ReadFile" || !json.Valid([]byte(v.ToolCallPart.Args)) {
						t.Fatal("工具调用重复或参数有误")
					}
					callID = v.ToolCallPart.ToolCallId
				}
			case *ai.InferenceStreamResponse_Usage:
				usage = v.Usage
			case *ai.InferenceStreamResponse_ResponseInfo:
				history = v.ResponseInfo
			case *ai.InferenceStreamResponse_Error:
				t.Fatalf("原生请求报错 %v", v.Error)
			}
		}
		if len(history.GetMessages()) != 1 {
			t.Fatal("缺少客户端保存对话所需的完整响应")
		}
		assistant := history.Messages[0]
		if id == "first" {
			if callID == "" || len(assistant.ToolCalls) != 1 || assistant.ToolCalls[0].ToolCallId != callID || assistant.ToolCalls[0].Args.GetFields()["path"].GetStringValue() != "file.txt" {
				t.Fatal("工具事件或工具历史不完整")
			}
			req.Messages = append(req.Messages, &ai.InferenceCoreMessage{Role: assistant.Role, ToolCalls: assistant.ToolCalls},
				&ai.InferenceCoreMessage{Role: ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_TOOL, Content: &ai.InferenceCoreMessage_ToolContent{ToolContent: &ai.InferenceToolResultContent{Parts: []*ai.InferenceToolResultPart{{ToolCallId: callID, ToolName: "ReadFile", Result: structpb.NewStringValue("tool-contents")}}}}})
		} else if !final || text.String() != "已完成" || assistant.GetContent() != text.String() || usage.GetTotalTokens() != 98 {
			t.Fatalf("文本、终态、历史或用量错误 %q %t %d", text.String(), final, usage.GetTotalTokens())
		}
	}
	send(nativeFinish())
	if _, err := stream.Receive(); !errors.Is(err, io.EOF) {
		t.Fatalf("会话没有正常结束 %v", err)
	}
	if calls.Load() != 2 {
		t.Fatalf("调用了 %d 次供应商", calls.Load())
	}
}

func TestGrokBuildNativeStream(t *testing.T) {
	client, model := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { nativeResponse(w) }))
	req := nativeQuestion()
	req.ModelId = proto.String(model)
	stream, err := client.Stream(t.Context(), connect.NewRequest(req))
	if err != nil {
		t.Fatal(err)
	}
	defer stream.Close()
	var answer strings.Builder
	for stream.Receive() {
		answer.WriteString(stream.Msg().GetTextPart().GetText())
	}
	if err := stream.Err(); err != nil {
		t.Fatal(err)
	}
	if answer.String() != "已完成" {
		t.Fatal("单次推理未收到完整正文")
	}
}

func TestGrokBuildNativeCancelAndRetry(t *testing.T) {
	var calls atomic.Int32
	started, stopped := make(chan struct{}), make(chan struct{})
	client, model := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		if calls.Add(1) == 1 {
			close(started)
			select {
			case <-r.Context().Done():
			case <-time.After(6 * time.Second):
				t.Error("客户端取消未中断供应商请求")
			}
			close(stopped)
			return
		}
		nativeResponse(w)
	}))
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	stream := client.RunInference(ctx)
	defer stream.CloseRequest()
	defer stream.CloseResponse()
	send := func(msg *ai.RunInferenceClientMessage) {
		t.Helper()
		if err := stream.Send(msg); err != nil {
			t.Fatal(err)
		}
	}
	receive := func() *ai.RunInferenceServerMessage {
		t.Helper()
		m, err := stream.Receive()
		if err != nil {
			t.Fatal(err)
		}
		return m
	}
	msg := nativeFirst(model)
	msg.GetRunRequest().Prewarm = true
	send(msg)
	if receive().GetRunReady() == nil || calls.Load() != 0 {
		t.Fatal("预热不应产生推理")
	}
	send(&ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_ResolveSubagentModels{ResolveSubagentModels: &ai.RunInferenceResolveSubagentModels{ResolutionId: "m", RequestedModels: []string{model, "missing"}}}})
	resolved := receive().GetSubagentModelsResolved()
	if resolved.GetResolutionId() != "m" || len(resolved.Models) != 2 || !resolved.Models[0].GetPolicy().GetValid() || resolved.Models[1].GetPolicy().GetValid() {
		t.Fatal("子代理模型未按启用状态解析")
	}
	send(nativeInvoke("stop", nativeQuestion()))
	select {
	case <-started:
	case <-ctx.Done():
		t.Fatal("模型请求未开始")
	}
	send(nativeInvoke("stop", nativeQuestion()))
	send(&ai.RunInferenceClientMessage{Message: &ai.RunInferenceClientMessage_CancelInvocation{CancelInvocation: &ai.RunInferenceCancelInvocation{InvocationId: "stop"}}})
	for {
		end := receive().GetInvocationEnd()
		if end == nil {
			continue
		}
		if end.InvocationId != "stop" || end.GetError().GetCode() != int32(connect.CodeCanceled) {
			t.Fatalf("取消终态错误 %v", end)
		}
		break
	}
	select {
	case <-stopped:
	case <-ctx.Done():
		t.Fatal("取消超时")
	}
	send(nativeInvoke("stop", nativeQuestion()))
	send(nativeInvoke("continue", nativeQuestion()))
	var got string
	for {
		m := receive()
		got += m.GetInvocationResponse().GetResponse().GetTextPart().GetText()
		if end := m.GetInvocationEnd(); end != nil {
			if end.InvocationId != "continue" || end.Error != nil {
				t.Fatalf("取消影响了后续请求 %v", end)
			}
			break
		}
	}
	send(nativeFinish())
	if got != "已完成" || calls.Load() != 2 {
		t.Fatalf("重复扣费或后续调用失败 %q %d", got, calls.Load())
	}
}

func TestGrokBuildNativeMediaAndErrors(t *testing.T) {
	var calls atomic.Int32
	proxy := grokProxyWithModel(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		for _, s := range []string{"data:image/png;base64,iVBORw0KGgo=", "测试图片", "abc"} {
			if !bytes.Contains(body, []byte(s)) {
				t.Errorf("缺少附件 %s", s)
			}
		}
		w.WriteHeader(http.StatusUnauthorized)
		fmt.Fprint(w, `{"error":{"message":"test-only-credential"}}`)
	}), "gpt-4o")
	model := grokCatalog(t, proxy, true).Models[0].Name
	client := aiserverv1connect.NewInferenceServiceClient(proxy, grokTestAPI)
	req := nativeQuestion()
	req.ModelId = proto.String(model)
	img := &ai.InferenceImagePart{Data: "data:image/png;base64,iVBORw0KGgo="}
	req.Messages[1].Content = &ai.InferenceCoreMessage_Parts{Parts: &ai.InferenceContentParts{Parts: []*ai.InferenceContentPart{
		{Part: &ai.InferenceContentPart_Text{Text: &ai.InferenceTextPart{Text: "测试图片"}}},
		{Part: &ai.InferenceContentPart_Image{Image: img}},
		{Part: &ai.InferenceContentPart_File{File: &ai.InferenceFilePart{Data: "YWJj", MediaType: "text/plain"}}},
	}}}
	stream, err := client.Stream(t.Context(), connect.NewRequest(req))
	if err != nil {
		t.Fatal(err)
	}
	defer stream.Close()
	var failure *ai.InferenceStreamError
	for stream.Receive() {
		frame := stream.Msg()
		if strings.Contains(frame.String(), "test-only-credential") {
			t.Fatal("上游错误暴露凭据")
		}
		if frame.GetError() != nil {
			failure = frame.GetError()
		}
	}
	if stream.Err() != nil || failure.GetErrorType() != ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_AUTHENTICATION || calls.Load() != 1 {
		t.Fatalf("渠道错误分类不正确 %v %v %d", stream.Err(), failure, calls.Load())
	}
	img.Data = "file:///forbidden"
	stream, err = client.Stream(t.Context(), connect.NewRequest(req))
	if err == nil {
		for stream.Receive() {
		}
		err = stream.Err()
		stream.Close()
	}
	if connect.CodeOf(err) != connect.CodeInvalidArgument || calls.Load() != 1 {
		t.Fatalf("非法引用进入了模型请求 %v", err)
	}
}

func TestGrokBuildNativeLongContext(t *testing.T) {
	var calls atomic.Int32
	long := strings.Repeat("x", (48155-266)*3)
	client, model := nativeModelClient(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Messages []struct {
				Content string `json:"content"`
			} `json:"messages"`
			Limit int `json:"max_tokens"`
		}
		if json.NewDecoder(r.Body).Decode(&req) != nil || len(req.Messages) != 1 || req.Messages[0].Content != long {
			t.Error("长对话被截断或发送了非法请求")
		}
		if calls.Add(1) != 1 || req.Limit <= 4096 || req.Limit+48155+1024 > 64000 {
			t.Errorf("未根据窗口动态调整原生上限 %d", req.Limit)
		}
		nativeResponse(w)
	}))
	query := func(text string) (string, bool) {
		t.Helper()
		req := &ai.InferenceStreamRequest{
			RequestedModel: &ai.InferenceRequestedModel{ModelId: model, Parameters: []*ai.InferenceModelParameterValue{{Id: "context", Value: "64000"}}},
			ModelConfig:    &ai.InferenceModelConfig{MaxTokens: proto.Int32(24085)},
			Messages:       []*ai.InferenceCoreMessage{nativeText(ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER, text)},
		}
		res, err := client.Stream(t.Context(), connect.NewRequest(req))
		if err != nil {
			t.Fatal(err)
		}
		defer res.Close()
		var answer string
		var exceeded bool
		for res.Receive() {
			answer += res.Msg().GetTextPart().GetText()
			if res.Msg().GetError().GetIsInputTokenLimitError() {
				exceeded = true
			}
		}
		if err := res.Err(); err != nil {
			t.Fatal(err)
		}
		return answer, exceeded
	}
	if s, exceeded := query(long); s != "已完成" || exceeded {
		t.Fatal("可容纳的长对话被拒绝")
	}
	if s, exceeded := query(strings.Repeat("x", 210000)); s != "" || !exceeded || calls.Load() != 1 {
		t.Fatal("输入已超限时应通知客户端压缩，不能发送或重试")
	}
}

func TestGrokBuildNativeLocalSelection(t *testing.T) {
	for _, tc := range []struct {
		name, selection string
		want            bool
	}{
		{"指定本地模型", "adapter-b", true}, {"未选择", "", false}, {"已停用", "adapter-a", false}, {"已移除", "missing", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var calls atomic.Int32
			httpClient := grokProxyWithModel(t, true, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls.Add(1)
				var body struct {
					Model string `json:"model"`
				}
				if json.NewDecoder(r.Body).Decode(&body) != nil || body.Model != "pinned-model" {
					t.Error("发送到错误的渠道")
				}
				nativeResponse(w)
			}), "pinned-model", func(c *config.Config) {
				c.Routing.GrokBuildMode = "connected"
				c.Routing.GrokBuildModelID = tc.selection
				c.ModelAdapters[0].ID = "adapter-a"
				c.ModelAdapters[1].ID = "adapter-b"
				other := c.ModelAdapters[1]
				other.ID, other.ModelID, other.DisplayName = "adapter-c", "other", "另一模型"
				c.ModelAdapters = append([]config.ModelAdapterConfig{other}, c.ModelAdapters...)
			})
			client := aiserverv1connect.NewInferenceServiceClient(httpClient, grokTestAPI)
			s := client.RunInference(t.Context())
			defer s.CloseResponse()
			defer s.CloseRequest()
			if err := s.Send(nativeFirst("client-default")); err != nil {
				t.Fatal(err)
			}
			msg, err := s.Receive()
			if !tc.want {
				if connect.CodeOf(err) != connect.CodeNotFound || calls.Load() != 0 {
					t.Fatalf("失效的指定模型不应调用其他渠道 %v", err)
				}
				return
			}
			if err != nil || msg.GetRunReady().GetResolvedModel().GetModelId() != "adapter-b" || calls.Load() != 0 {
				t.Fatalf("没有按本地选择握手 %v", err)
			}
			if msg.GetRunReady().GetRoutedModelDisplayName() != "pinned-model" {
				t.Error("选定本地模型后，原生会话缺少实际调用的模型名")
			}
			req := nativeQuestion()
			req.RequestedModel = &ai.InferenceRequestedModel{ModelId: "client-default"}
			if err := s.Send(nativeInvoke("pinned", req)); err != nil {
				t.Fatal(err)
			}
			if err := s.Send(nativeFinish()); err != nil {
				t.Fatal(err)
			}
			var text strings.Builder
			for {
				m, err := s.Receive()
				if errors.Is(err, io.EOF) {
					break
				}
				if err != nil {
					t.Fatal(err)
				}
				if m.GetInvocationEnd().GetError() != nil {
					t.Fatal("绑定后单次调用未沿用模型")
				}
				text.WriteString(m.GetInvocationResponse().GetResponse().GetTextPart().GetText())
			}
			if text.String() != "已完成" || calls.Load() != 1 {
				t.Fatalf("实际推理调用数量有误 %d", calls.Load())
			}
		})
	}
}
