package forwarder

import (
	"context"
	"errors"
	"math"
	"strings"
	"time"

	"connectrpc.com/connect"
	"github.com/google/uuid"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/types/known/structpb"

	ai "cursor/gen/aiserverv1"
	modeladapter "cursor/internal/backend/agent/model"
	"cursor/internal/logger"
)

type inferenceSender func(*ai.InferenceStreamResponse) error

// 流式事件负责实时显示，完整响应由客户端持久化并用于下一次工具回传。
type inferenceResponse struct {
	send            inferenceSender
	message         *ai.InferenceResponseMessage
	text, thinking  strings.Builder
	usage           turnUsageSnapshot
	reasoningTokens int64
}

func (out *inferenceResponse) event(e modeladapter.ModelEvent) error {
	switch e.Kind {
	case modeladapter.ModelEventKindTextDelta:
		if e.Text == "" {
			return nil
		}
		out.text.WriteString(e.Text)
		return out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_TextPart{TextPart: &ai.InferenceTextStreamPart{Text: e.Text}}})
	case modeladapter.ModelEventKindThinkingDelta:
		if e.Text == "" || e.ThinkingOpaque {
			return nil
		}
		out.thinking.WriteString(e.Text)
		return out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_ThinkingPart{ThinkingPart: &ai.InferenceThinkingStreamPart{Text: e.Text}}})
	case modeladapter.ModelEventKindThinkingCompleted:
		return out.finishThinking(e.ThinkingSignature)
	case modeladapter.ModelEventKindToolLikeCompleted:
		inv := e.ToolInvocation
		if inv == nil || inv.ToolName == "" {
			return errors.New("模型返回了无效的工具调用")
		}
		args := string(inv.ArgsJSON)
		if args == "" {
			args = "{}"
		}
		parsed := new(structpb.Struct)
		if err := parsed.UnmarshalJSON([]byte(args)); err != nil {
			return errors.New("模型返回的工具参数不是 JSON 对象")
		}
		id := firstNonEmpty(inv.CallID, e.ToolCallID, uuid.NewString())
		for _, prev := range out.message.ToolCalls {
			if prev.ToolCallId == id {
				return errors.New("模型重复使用工具调用标识")
			}
		}
		i := int32(len(out.message.ToolCalls))
		out.message.ToolCalls = append(out.message.ToolCalls, &ai.InferenceToolCall{ToolCallId: id, ToolName: inv.ToolName, Args: parsed, RawToolCallArgs: &args})
		return out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_ToolCallPart{ToolCallPart: &ai.InferenceToolCallStreamPart{
			ToolCallId: id, ToolName: inv.ToolName, Args: args, IsComplete: true, ToolIndex: &i,
		}}})
	case modeladapter.ModelEventKindTurnFinished:
		u := &out.usage
		u.Provider = firstNonEmpty(e.Provider, u.Provider)
		u.Model = firstNonEmpty(e.Model, u.Model)
		u.GroupName = e.GroupName
		u.InputTokens, u.OutputTokens = e.InputTokens, e.OutputTokens
		u.CacheReadTokens, u.CacheWriteTokens = e.CacheReadTokens, e.CacheWriteTokens
		u.UsagePresent, u.CacheReadPresent, u.CacheWritePresent = e.UsagePresent, e.CacheReadPresent, e.CacheWritePresent
		out.reasoningTokens = e.ReasoningTokens
	case modeladapter.ModelEventKindProviderError:
		if e.Err != nil {
			return e.Err
		}
		return errors.New("上游模型请求失败")
	}
	return nil
}

func (out *inferenceResponse) finishThinking(sig string) error {
	if out.thinking.Len() == 0 && sig == "" {
		return nil
	}
	p := &ai.InferenceReasoningPart{Text: out.thinking.String()}
	out.thinking.Reset()
	if sig != "" {
		p.Signature = &sig
	}
	out.message.ReasoningParts = append(out.message.ReasoningParts, p)
	return out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_ThinkingPart{ThinkingPart: &ai.InferenceThinkingStreamPart{Signature: p.Signature, IsFinal: true}}})
}

func inferenceTokenCount(n int64) int32 { return int32(min(int64(math.MaxInt32), max(int64(0), n))) }

func (out *inferenceResponse) complete(model inferenceModel) error {
	if err := out.finishThinking(""); err != nil {
		return err
	}
	if out.text.Len() == 0 && len(out.message.ToolCalls) == 0 {
		return errors.New("模型没有返回正文或工具调用")
	}
	if out.text.Len() > 0 {
		out.message.Content = proto.String(out.text.String())
	}
	u := out.usage
	if u.UsagePresent || u.hasAny() {
		usage := &ai.InferenceUsageInfo{PromptTokens: inferenceTokenCount(u.promptTokensTotal()), CompletionTokens: inferenceTokenCount(u.OutputTokens), TotalTokens: proto.Int32(inferenceTokenCount(u.requestTokensTotal()))}
		if err := out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_Usage{Usage: usage}}); err != nil {
			return err
		}
		extended := &ai.InferenceExtendedUsageInfo{InputTokens: inferenceTokenCount(u.InputTokens), OutputTokens: usage.CompletionTokens,
			CacheReadTokens: inferenceTokenCount(u.CacheReadTokens), CacheWriteTokens: inferenceTokenCount(u.CacheWriteTokens),
			ContextInputTokens: &usage.PromptTokens, MaxTokens: inferenceTokenCount(int64(model.window))}
		if out.reasoningTokens > 0 {
			extended.ReasoningTokens = proto.Int32(inferenceTokenCount(out.reasoningTokens))
		}
		if err := out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_ExtendedUsage{ExtendedUsage: extended}}); err != nil {
			return err
		}
	}
	info := &ai.InferenceResponseInfo{Id: uuid.NewString(), Model: model.requested.ModelId, CreatedAt: time.Now().UnixMilli(), Messages: []*ai.InferenceResponseMessage{out.message}}
	if err := out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_ResponseInfo{ResponseInfo: info}}); err != nil {
		return err
	}
	// 客户端把 is_final 当作独立的结束事件，同一帧的文本不会显示。
	return out.send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_TextPart{TextPart: &ai.InferenceTextStreamPart{IsFinal: true}}})
}

// 原始错误可能包含请求、地址与鉴权信息，客户端和用量记录只接收分类后的信息。
func inferenceFailure(err error) *ai.InferenceStreamError {
	failure := &ai.InferenceStreamError{Message: "本地模型调用失败，请检查渠道配置与连接", Code: "provider_error", ErrorType: ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_UNKNOWN}
	var budget *modeladapter.ContextBudgetExceededError
	if errors.As(err, &budget) || isContextLengthExceededError(err) {
		failure.Code = "context_length_exceeded"
		failure.Message = "输入超出所选模型的上下文窗口，请压缩对话或选择更大的上下文"
		failure.ErrorType = ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_INPUT_TOKEN_LIMIT
		failure.IsInputTokenLimitError = true
		return failure
	}
	switch extractUsageErrorCodeFromCause(err) {
	case "401":
		failure.Code, failure.Message, failure.ErrorType = "authentication_error", "模型渠道鉴权失败，请检查密钥", ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_AUTHENTICATION
	case "403":
		failure.Code, failure.Message, failure.ErrorType = "permission_denied", "当前渠道没有使用该模型的权限", ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_PERMISSION
	case "429":
		failure.Code, failure.Message, failure.ErrorType = "rate_limit_exceeded", "模型渠道限流或额度不足", ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_RATE_LIMIT
	case "502", "503", "504":
		failure.Code, failure.Message, failure.ErrorType = "overloaded", "模型渠道暂时不可用", ai.InferenceStreamErrorType_INFERENCE_STREAM_ERROR_TYPE_OVERLOADED
	}
	return failure
}

func (service *Service) invokeInference(ctx context.Context, run *ai.RunInferenceRunRequest, model inferenceModel, requestID, invocationID string, req *ai.InferenceStreamRequest, send inferenceSender, turn *inferenceTurn) error {
	if req == nil {
		return connect.NewError(connect.CodeInvalidArgument, errors.New("缺少模型请求"))
	}
	override, err := model.invocationSelection(req, run)
	if err != nil {
		return err
	}
	if !model.pinned && override.GetModelId() != "" && !proto.Equal(override, model.requested) {
		model, err = service.resolveInferenceModel(ctx, override, false)
		if err != nil {
			return err
		}
	}
	request, err := inferenceRequest(req, model, run, requestID, invocationID)
	if err != nil {
		logger.Warnf("Grok Build 推理输入未通过校验 messages=%d tools=%d reason=%s", len(req.Messages), len(req.Tools), err)
		return connect.NewError(connect.CodeInvalidArgument, err)
	}
	if err := send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_InvocationId{InvocationId: &ai.InferenceInvocationIdInfo{InvocationId: invocationID}}}); err != nil {
		return err
	}
	out := inferenceResponse{send: send, message: &ai.InferenceResponseMessage{Id: uuid.NewString(), Role: ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_ASSISTANT},
		usage: turnUsageSnapshot{Model: model.name, LogicalModel: model.name, Provider: model.provider, Role: request.Role, ExecutionMode: request.ExecutionMode}}
	if model.pickerOnly {
		request.ModelID = ""
	}
	reply := service.inferencePickerReply(run, req, request)
	if model.pickerOnly && reply == "" {
		reply = pickerHeader + "  所选模型已不可用，本条消息未发送。请发送 `选模型` 重新选择。"
	}
	if reply != "" {
		if err := out.event(modeladapter.ModelEvent{Kind: modeladapter.ModelEventKindTextDelta, Text: reply}); err != nil {
			return err
		}
		return out.complete(model)
	}
	if service.needsVisionProxy(request.ModelID, request.ModelName, request.Messages) {
		request.Messages = service.synthesizeImageDescriptions(ctx, requestID, request.ConversationID, request.Messages, model.name)
	}
	primary := turn != nil && request.Role == "parent" && !run.GetIsSummarizeAction()
	if primary {
		turn.start(invocationID)
	}
	err = service.provider.StartStream(ctx, request, out.event)
	if err == nil {
		err = out.complete(model)
	}
	status, detail := "completed", ""
	var failure *ai.InferenceStreamError
	if ctx.Err() != nil {
		status = "canceled"
	} else if err != nil {
		failure = inferenceFailure(err)
		status, detail = "provider_error", failure.Message
		out.usage.ErrorCode = firstNonEmpty(extractUsageErrorCodeFromCause(err), failure.Code)
	}
	if primary {
		turn.finish(invocationID, status)
	}
	if usageErr := upsertStandaloneUsageSnapshot(service.usageStore, requestID, invocationID, status, out.usage, detail); usageErr != nil {
		logger.Warnf("本地推理用量写入失败")
	}
	logger.Infof("Grok Build 本地推理 status=%s messages=%d tools=%d calls=%d text=%t input=%d output=%d code=%s",
		status, len(req.Messages), len(req.Tools), len(out.message.ToolCalls), out.text.Len() != 0, out.usage.promptTokensTotal(), out.usage.OutputTokens, out.usage.ErrorCode)
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if failure != nil {
		return send(&ai.InferenceStreamResponse{Response: &ai.InferenceStreamResponse_Error{Error: failure}})
	}
	return nil
}
