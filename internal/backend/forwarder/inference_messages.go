package forwarder

import (
	"encoding/base64"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"strings"
	"unicode/utf8"

	ai "cursor/gen/aiserverv1"
	modeladapter "cursor/internal/backend/agent/model"
)

// 新版客户端已组装系统提示、工作区上下文和工具目录。只转换表示，不再次编译提示词。
func inferenceRequest(req *ai.InferenceStreamRequest, model inferenceModel, run *ai.RunInferenceRunRequest, requestID, invocationID string) (ProviderRequest, error) {
	modeName := firstNonEmpty(run.GetTurnAgentMode(), run.GetAgentMode(), "agent")
	if modeName == "chat" {
		modeName = "ask"
	}
	mode, err := parseModeAlias(modeName)
	if err != nil {
		mode, _ = parseModeAlias("agent")
	}
	out := ProviderRequest{
		RequestID: requestID, RunID: requestID, ModelCallID: invocationID,
		ConversationID: firstNonEmpty(req.GetConversationId(), run.GetConversationId(), requestID),
		ModelID:        model.requested.ModelId, ModelName: model.name, Mode: mode, MaxMode: model.requested.MaxMode, ThinkingEffort: model.effort,
		RequestedContextWindowTokens: model.requestedWindow, ContextWindowTokens: model.window, MaxTokens: model.output,
		RequestKnobs: make(map[string]any), Role: "parent", ExecutionMode: "parent",
	}
	if req.GetSubagentType() != "" || run.GetSubagentTypeName() != "" {
		out.Role = "subagent"
		out.ExecutionMode = "subagent"
	}
	if cfg := req.GetModelConfig(); cfg != nil {
		if limit := int(cfg.GetMaxTokens()); limit > 0 && (out.MaxTokens <= 0 || limit < out.MaxTokens) {
			out.MaxTokens = limit
		}
		if t := cfg.Temperature; t != nil && !math.IsNaN(float64(*t)) && *t >= 0 && *t <= 2 {
			out.RequestKnobs["temperature"] = float64(*t)
		}
		if p := cfg.TopP; p != nil && *p > 0 && *p <= 1 {
			out.RequestKnobs["top_p"] = float64(*p)
		}
		if len(cfg.StopSequences) > 0 {
			out.RequestKnobs["stop"] = cfg.StopSequences
		}
	}
	if out.MaxTokens <= 0 {
		out.MaxTokens = providerDefaultMaxOutputTokens
	}
	for _, msg := range req.GetMessages() {
		messages, err := inferenceMessages(msg, model.provider)
		if err != nil {
			return ProviderRequest{}, err
		}
		out.Messages = append(out.Messages, messages...)
	}
	if len(out.Messages) == 0 {
		return ProviderRequest{}, errors.New("推理请求没有消息")
	}
	for _, tool := range req.GetTools() {
		name := strings.TrimSpace(tool.GetName())
		if name == "" {
			return ProviderRequest{}, errors.New("工具名称不能为空")
		}
		params := tool.GetParameters().AsMap()
		if len(params) == 0 {
			params = map[string]any{"type": "object", "properties": map[string]any{}}
		}
		raw, err := json.Marshal(map[string]any{"type": "function", "function": map[string]any{"name": name, "description": tool.GetDescription(), "parameters": params}})
		if err != nil {
			return ProviderRequest{}, errors.New("工具参数格式错误")
		}
		out.Tools = append(out.Tools, raw)
	}
	return out, nil
}

func inferenceMessages(msg *ai.InferenceCoreMessage, provider string) ([]modeladapter.Message, error) {
	var out modeladapter.Message
	switch msg.GetRole() {
	case ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_SYSTEM:
		out.Role = "system"
	case ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER:
		out.Role = "user"
	case ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_ASSISTANT:
		out.Role = "assistant"
	case ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_TOOL:
		return inferenceToolResults(msg.GetToolContent())
	default:
		return nil, errors.New("不支持的消息角色")
	}
	out.Content = msg.GetText()
	if content := msg.GetParts(); content != nil {
		parts, err := inferenceParts(content.Parts)
		if err != nil {
			return nil, err
		}
		out.ContentParts = parts
		out.Content = modeladapter.CollapseTextContentParts(parts)
	}
	if out.Role != "assistant" {
		return []modeladapter.Message{out}, nil
	}
	if out.Content == "" {
		out.Content = strings.Join(msg.AssistantTextParts, "")
	}
	for _, part := range msg.GetReasoningParts() {
		if part.GetIsRedacted() {
			continue
		}
		out.ReasoningContent += part.GetText()
		if part.GetSignature() != "" {
			out.ReasoningSignature = part.GetSignature()
			switch provider {
			case "anthropic":
				out.ReasoningSignatureSource = modeladapter.ReasoningSignatureSourceAnthropic
			case "openai-responses", "openai_responses":
				out.ReasoningSignatureSource = modeladapter.ReasoningSignatureSourceOpenAIResponses
			}
		}
	}
	for idx, call := range msg.GetToolCalls() {
		if call.GetToolName() == "" || call.GetToolCallId() == "" {
			return nil, errors.New("历史工具调用缺少名称或标识")
		}
		args := call.GetRawToolCallArgs()
		if !json.Valid([]byte(args)) {
			b, err := json.Marshal(call.GetArgs().AsMap())
			if err != nil {
				return nil, errors.New("历史工具参数无法解析")
			}
			args = string(b)
		}
		out.ToolCalls = append(out.ToolCalls, modeladapter.ToolCallDescriptor{ID: call.ToolCallId, Index: idx, Type: "function", Function: modeladapter.ToolCallFunctionShape{Name: call.ToolName, Arguments: args}})
	}
	return []modeladapter.Message{out}, nil
}

func inferenceToolResults(content *ai.InferenceToolResultContent) ([]modeladapter.Message, error) {
	if len(content.GetParts()) == 0 {
		return nil, errors.New("工具消息没有结果")
	}
	var results []modeladapter.Message
	var images []modeladapter.ContentPart
	for _, part := range content.GetParts() {
		if part.GetToolCallId() == "" {
			return nil, errors.New("工具结果缺少调用标识")
		}
		result := modeladapter.Message{Role: "tool", Name: part.GetToolName(), ToolCallID: part.GetToolCallId()}
		if val := part.GetResult(); val != nil {
			value := val.AsInterface()
			if str, ok := value.(string); ok {
				result.Content = str
			} else {
				data, err := json.Marshal(value)
				if err != nil {
					return nil, errors.New("工具结果无法解析")
				}
				result.Content = string(data)
			}
		}
		parts, err := inferenceParts(part.GetExperimentalContent())
		if err != nil {
			return nil, err
		}
		if result.Content == "" {
			result.Content = modeladapter.CollapseTextContentParts(parts)
		}
		if part.GetIsError() || part.GetCursorToolCallIsError() {
			result.Content = "工具执行失败\n" + result.Content
		}
		results = append(results, result)
		for _, p := range parts {
			if p.Image != nil {
				images = append(images, p)
			}
		}
	}
	// 要先回答同一批次的全部工具调用。部分兼容接口只接受 user 角色携带图片。
	if len(images) > 0 {
		results = append(results, modeladapter.Message{Role: "user", ContentParts: images})
	}
	return results, nil
}

func inferenceParts(parts []*ai.InferenceContentPart) ([]modeladapter.ContentPart, error) {
	var result []modeladapter.ContentPart
	for _, p := range parts {
		if t := p.GetText(); t != nil {
			result = append(result, modeladapter.ContentPart{Type: "text", Text: t.Text})
			continue
		}
		var raw, mime string
		if img := p.GetImage(); img != nil {
			raw, mime = img.Data, img.GetMimeType()
		} else if file := p.GetFile(); file != nil {
			raw, mime = file.Data, file.MediaType
		} else {
			return nil, errors.New("不支持的附件格式")
		}
		// 附件只接受客户端随请求提交的数据，绝不将模型消息中的路径或地址作为读取指令。
		if strings.HasPrefix(raw, "data:") {
			header, payload, ok := strings.Cut(raw, ",")
			if !ok || !strings.HasSuffix(header, ";base64") {
				return nil, errors.New("附件数据格式错误")
			}
			mime, raw = strings.TrimSuffix(header[5:], ";base64"), payload
		}
		data, err := base64.StdEncoding.DecodeString(raw)
		if err != nil {
			data, err = base64.RawStdEncoding.DecodeString(raw)
		}
		if err != nil || len(data) == 0 {
			return nil, errors.New("附件需要内嵌的 Base64 数据")
		}
		if mime == "" {
			mime = http.DetectContentType(data)
		}
		if strings.HasPrefix(mime, "image/") {
			result = append(result, modeladapter.ContentPart{Type: "image", Image: &modeladapter.ImageContent{Data: data, MIMEType: mime}})
		} else if p.GetFile() != nil && utf8.Valid(data) && (strings.HasPrefix(mime, "text/") || mime == "application/json" || mime == "application/xml") {
			result = append(result, modeladapter.ContentPart{Type: "text", Text: string(data)})
		} else {
			return nil, errors.New("当前模型接口只接受图片或文本附件，请先将文件内容提取为文本")
		}
	}
	return result, nil
}
