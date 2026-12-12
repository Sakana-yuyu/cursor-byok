package forwarder

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"cursor/gen/agentv1"
	modeladapter "cursor/internal/backend/agent/model"
	legacyruntime "cursor/internal/runtime"
)

type budgetChannelResolver struct {
	fixedContextWindowResolver
	channel legacyruntime.ResolvedChannel
}

func (r budgetChannelResolver) SelectChannelForModel(context.Context, string) (*legacyruntime.ResolvedChannel, error) {
	return &r.channel, nil
}

func TestContextBudgetAcrossModelsAndRoles(t *testing.T) {
	const chat = `data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}` + "\n\n" +
		`data: [DONE]` + "\n\n"
	const responses = `data: {"type":"response.output_text.delta","delta":"ok"}` + "\n\n" +
		`data: {"type":"response.completed","response":{"id":"resp_ok","status":"completed"}}` + "\n\n"
	const anthropic = "event: message_start\n" +
		`data: {"type":"message_start","message":{}}` + "\n\n" +
		"event: content_block_start\n" +
		`data: {"type":"content_block_start","index":0,"content_block":{"type":"text"}}` + "\n\n" +
		"event: content_block_delta\n" +
		`data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}` + "\n\n" +
		"event: content_block_stop\n" +
		`data: {"type":"content_block_stop","index":0}` + "\n\n" +
		"event: message_stop\n" +
		`data: {"type":"message_stop"}` + "\n\n"
	const gemini = `data: {"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}` + "\n\n"
	long := strings.Repeat("x", 144000)
	escaped := strings.Repeat("\\", 72000)
	for _, tc := range []struct {
		model, provider, role, field, body, reply string
		window, requested, limit                  int
	}{
		{"gpt-4o", "openai", "subagent", "max_tokens", long, chat, 64000, 24085, 16384},
		{"gpt-5", "openai", "worker", "max_completion_tokens", escaped, chat, 64000, 24085, 24085},
		{"gpt-5.4", "openai", "supervisor", "max_output_tokens", escaped, responses, 64000, 24085, 24085},
		{"claude-sonnet-4-6", "anthropic", "parent", "max_tokens", long, anthropic, 64000, 24085, 20000},
		{"gemini-2.5-pro", "gemini", "subagent", "maxOutputTokens", escaped, gemini, 64000, 24085, 24085},
		{"qwen3-8-max-preview", "openai", "parent", "max_tokens", strings.Repeat("x", 15000), chat, 8192, 4096, 4096},
		{"relay-custom-model", "openai", "", "max_tokens", strings.Repeat("x", 15000), chat, 8192, 0, 4096},
		{"glm-5.3-flash", "openai", "worker", "max_tokens", "short", chat, 200000, 150000, 128000},
	} {
		t.Run(tc.model, func(t *testing.T) {
			var calls atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				calls.Add(1)
				raw, err := io.ReadAll(r.Body)
				if err != nil {
					t.Error(err)
					return
				}
				var body map[string]any
				if err := json.Unmarshal(raw, &body); err != nil {
					t.Error(err)
					return
				}
				if tc.provider == "gemini" {
					body, _ = body["generationConfig"].(map[string]any)
				}
				output, _ := body[tc.field].(float64)
				input := modeladapter.EstimateContextTextTokens(string(raw)) + 256
				want := min(tc.limit, tc.window-int(input)-1024)
				if output < 1 || int(output) != want {
					t.Errorf("发送预算错误，输入 %d，%s 为 %v，窗口 %d", input, tc.field, output, tc.window)
				}
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = io.WriteString(w, tc.reply)
			}))
			defer server.Close()
			channel := legacyruntime.ResolvedChannel{
				ID: "budget", Provider: tc.provider, Model: tc.model, BaseURL: server.URL, APIKey: "local-test",
				ContextWindowTokens: tc.window, ProtocolMode: "fixed",
			}
			if tc.provider == "anthropic" {
				channel.AnthropicMaxTokens = tc.limit
			}
			if tc.provider == "openai" {
				channel.ProtocolGroup, channel.OpenAIEndpoint = "chat_completions", "/v1/chat/completions"
				if tc.field == "max_output_tokens" {
					channel.ProtocolGroup, channel.OpenAIEndpoint = "responses", "/v1/responses"
				}
			}
			req := ProviderRequest{
				Role: tc.role, ExecutionMode: tc.role, ModelID: channel.ID, MaxTokens: tc.requested,
				Messages: []modeladapter.Message{{Role: "user", Content: tc.body}},
			}
			var text string
			err := NewProviderGateway(budgetChannelResolver{channel: channel}).StartStream(context.Background(), req, func(event modeladapter.ModelEvent) error {
				if event.Kind == modeladapter.ModelEventKindTextDelta {
					text += event.Text
				}
				return nil
			})
			if err != nil || calls.Load() != 1 || text != "ok" {
				t.Fatalf("模型调用失败，发送 %d 次，回复 %q，错误 %v", calls.Load(), text, err)
			}
		})
	}
}

func TestContextBudgetContinuationRespectsModelOutputLimit(t *testing.T) {
	maxTokens, _ := (&Service{}).resolveProviderOutputBudget("internal-id", "gpt-4o",
		&ConversationFile{TokenDetailsMaxTokens: 128000}, thinkingBudgetCompiled(), "", 32768)
	if maxTokens != 16384 {
		t.Fatalf("续写将输出上限提升到 %d，超过模型目录限制 16384", maxTokens)
	}
}

func TestContextBudgetContinuationFitsBeforeHTTP(t *testing.T) {
	for _, tc := range []struct {
		name, content string
	}{
		// 单条 user 消息的固定开销为 266，复现本次 48155 + 24085 > 64000。
		{"logical", strings.Repeat("x", (48155-266)*3)},
		// 反斜杠序列化后翻倍，仅在最终请求体检查时超限。
		{"wire", strings.Repeat("\\", 72000)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			h := newContextBudgetE2EHarness(t)
			req := ProviderRequest{
				Role: "parent", ExecutionMode: "parent", ModelID: "budget-e2e-channel",
				ContextWindowTokens: 64000, MaxTokens: 24085,
				Messages: []modeladapter.Message{{Role: "user", Content: tc.content}},
			}
			if err := h.gateway.base.StartStream(context.Background(), req, func(modeladapter.ModelEvent) error { return nil }); err != nil {
				t.Fatal(err)
			}
			wires := h.wireSnapshot()
			if len(wires) != 1 {
				t.Fatalf("实际 HTTP 请求次数为 %d，期望 1", len(wires))
			}
			wire := wires[0]
			t.Logf("最终输入估算 %d，输出上限 %d，窗口 64000", wire.input, wire.output)
			if wire.output <= 4096 || wire.input+int64(wire.output)+1024 > 64000 {
				t.Fatalf("续写预算异常，输入 %d，输出 %d", wire.input, wire.output)
			}
			messages := wire.body["messages"].([]any)
			if messages[len(messages)-1].(map[string]any)["content"] != tc.content {
				t.Fatal("调整输出上限不应截断原始消息")
			}
		})
	}
}

func TestContextBudgetContinuationPreservesExplicitOverride(t *testing.T) {
	h := newContextBudgetE2EHarness(t)
	req := ProviderRequest{
		Role: "parent", ExecutionMode: "parent", ModelID: "budget-e2e-channel",
		ContextWindowTokens: 64000, MaxTokens: 24085,
		RequestBodyOverride: map[string]any{"max_tokens": 24085, "messages": []any{
			map[string]any{"role": "user", "content": strings.Repeat("x", 144000)},
		}},
	}
	err := h.gateway.base.StartStream(context.Background(), req, func(modeladapter.ModelEvent) error { return nil })
	var overflow *modeladapter.ContextBudgetExceededError
	if !errors.As(err, &overflow) || overflow.MaxOutputTokens != 24085 || len(h.wireSnapshot()) != 0 {
		t.Fatalf("显式覆盖的请求应在发送前拒绝，实际错误为 %v", err)
	}
}

func TestContextBudgetContinuationCompactsAfterThinkingOnlyPass(t *testing.T) {
	h := newContextBudgetE2EHarness(t)
	conversation := contextProjectionTestConversation(t, 12)
	conversation.CurrentTurnSeq = 12
	conversation.CurrentRequestID = "request-12"
	conversation.CurrentLoopStatus = "completed"
	if _, err := h.service.store.SaveConversationWithEntries(conversation.ConversationID, conversation, conversation.Entries); err != nil {
		t.Fatal(err)
	}
	// 首次只输出思考并截断，续写时输入本身超限，必须能进入既有的压缩流程。
	var first atomic.Bool
	h.gateway.rejectParents = 1
	h.gateway.rejectWindow = 64000
	h.service.provider = providerGatewayFunc(func(ctx context.Context, req ProviderRequest, sink func(modeladapter.ModelEvent) error) error {
		if first.CompareAndSwap(false, true) {
			if err := sink(modeladapter.ModelEvent{Kind: modeladapter.ModelEventKindThinkingDelta, Text: "分析中"}); err != nil {
				return err
			}
			return sink(modeladapter.ModelEvent{Kind: modeladapter.ModelEventKindTurnFinished, FinishReason: "length", OutputTokens: 4096, UsagePresent: true})
		}
		return h.gateway.StartStream(ctx, req, sink)
	})
	if err := h.run(t, "budget-after-thinking", conversation.ConversationID, "budget-msg", "继续处理", "64000", false); err != nil {
		t.Fatal(err)
	}
	stream, _ := h.wait(t, "budget-after-thinking")
	if stream.Status != StreamStatusCompleted || stream.ContextBudgetRetryCount != 1 {
		t.Fatalf("续写恢复失败，状态 %s，压缩重试 %d，错误 %s", stream.Status, stream.ContextBudgetRetryCount, contextBudgetE2ETerminal(h.service, stream).TerminalErrorMessage)
	}
}

func TestContextBudgetContinuationDoesNotReplayCurrentTool(t *testing.T) {
	h := newContextBudgetE2EHarness(t)
	conversation := testConversation([]HistoryEntry{testUserMessageEntry(t, 1, "budget-tool", "继续处理")})
	saved, err := h.service.store.SaveConversationWithEntries(conversation.ConversationID, conversation, conversation.Entries)
	if err != nil {
		t.Fatal(err)
	}
	stream, err := h.service.broker.OpenStream("budget-tool", saved.ConversationID, 1, "model", "model", agentv1.AgentMode_AGENT_MODE_AGENT, "继续处理")
	if err != nil {
		t.Fatal(err)
	}
	stream.CheckpointConversation = cloneConversationFile(saved)
	stream.ToolInvocationCount = 1
	stream.Status = StreamStatusStreaming
	cause := &modeladapter.ContextBudgetExceededError{ContextWindowTokens: 64000, EstimatedInputTokens: 64000, MaxOutputTokens: 4096}
	if err := h.service.handleProviderDoneEvent(stream, &streamProviderEvent{Err: cause}); err != nil {
		t.Fatal(err)
	}
	if stream.ContextBudgetRetryCount != 0 || stream.Status != StreamStatusFailed {
		t.Fatalf("本次调用已触发工具，状态 %s，重试次数 %d", stream.Status, stream.ContextBudgetRetryCount)
	}
}
