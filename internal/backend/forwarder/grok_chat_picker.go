package forwarder

import (
	"fmt"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"

	ai "cursor/gen/aiserverv1"
	modeladapter "cursor/internal/backend/agent/model"
	legacyruntime "cursor/internal/runtime"
)

type grokChatPicker struct {
	mu      sync.Mutex
	offered map[legacyruntime.GrokBuildScope][]string
}

type grokMenuSettings interface {
	GrokBuildMenu(string) legacyruntime.GrokBuildMenu
	SetGrokBuildChatModel(legacyruntime.GrokBuildScope, string) error
}

func (service *Service) chatMenu(conversationID string) legacyruntime.GrokBuildMenu {
	if settings, ok := service.resolver.(grokMenuSettings); ok {
		return settings.GrokBuildMenu(conversationID)
	}
	return legacyruntime.GrokBuildMenu{}
}

// 客户端发来目录中的渠道 ID 时保留原生选择和档位；官方占位名称只用于进入本地选模。
func (service *Service) chatModelBinding(conversationID, requested string) *ai.InferenceRequestedModel {
	menu := service.chatMenu(conversationID)
	if !menu.Enabled {
		if id := service.grokBuildSelection(); id != "" {
			return &ai.InferenceRequestedModel{ModelId: id}
		}
		return nil
	}
	base, _, _, _ := parseRuntimeModelVariantString(requested)
	for _, m := range menu.Models {
		if m.ID == requested || m.ID == base {
			return nil
		}
	}
	choice := menu.CurrentChoice()
	if choice.ID == "" {
		return nil
	}
	model := &ai.InferenceRequestedModel{ModelId: choice.ID}
	if choice.Effort != "" {
		model.Parameters = []*ai.InferenceModelParameterValue{{Id: runtimeThinkingEffortParameterID, Value: choice.Effort}}
	}
	return model
}

var pickerCommand = regexp.MustCompile(`^选模型(?:[ \t]+(默认|[0-9]{1,6}))?$`)

const pickerHeader = "**本地选模**"

func parsePickerCommand(text string) []string {
	text = strings.TrimSpace(text)
	if !strings.Contains(text, "选模型") {
		return nil
	}
	for _, tag := range []string{"user_query", "user_request", "user_message"} {
		if inner, ok := strings.CutPrefix(text, "<"+tag+">"); ok {
			if body, ok := strings.CutSuffix(inner, "</"+tag+">"); ok {
				text = strings.TrimSpace(body)
			}
			break
		}
	}
	return pickerCommand.FindStringSubmatch(text)
}

// 只把最后一段明确标记的用户输入当作指令，避免把引用、附件或工具结果当成用户操作。
func pickerUserText(msg modeladapter.Message) string {
	if msg.Role != "user" {
		return ""
	}
	parts := msg.ContentParts
	if len(parts) == 0 {
		return msg.Content
	}
	for _, part := range parts {
		if part.Image != nil {
			return ""
		}
	}
	text := strings.TrimSpace(parts[len(parts)-1].Text)
	if len(parts) > 1 && !strings.HasPrefix(text, "<user_") {
		return ""
	}
	return text
}

func (service *Service) inferencePickerReply(run *ai.RunInferenceRunRequest, req *ai.InferenceStreamRequest, request ProviderRequest) string {
	if request.Role != "parent" || req.GetIsSimulatedMsg() || req.GetAutomationId() != "" || req.GetAutomationConversationCall() || run.GetIsSummarizeAction() || len(req.Messages) == 0 || len(request.Messages) == 0 {
		return ""
	}
	last := req.Messages[len(req.Messages)-1]
	if last.GetRole() != ai.InferenceMessageRole_INFERENCE_MESSAGE_ROLE_USER || last.GetCursorIsSummary() {
		return ""
	}
	text := pickerUserText(request.Messages[len(request.Messages)-1])
	return service.chatPickerReply(firstNonEmpty(run.GetConversationId(), req.GetConversationId()), request.ModelID, text)
}

func pickerLabel(m legacyruntime.GrokBuildModel) string {
	label := firstNonEmpty(m.Name, m.Model)
	if m.GroupName != "" {
		label = m.GroupName + " / " + label
	}
	return strings.ReplaceAll(strings.Join(strings.Fields(label), " "), "`", "′")
}

func (service *Service) chatPickerReply(conversationID, current, text string) string {
	command := parsePickerCommand(text)
	if command == nil {
		return ""
	}
	settings, ok := service.resolver.(grokMenuSettings)
	if !ok {
		return ""
	}
	menu := settings.GrokBuildMenu(conversationID)
	if !menu.Enabled {
		return ""
	}
	models := menu.Models
	if conversationID == "" {
		return pickerHeader + "  这条请求没有对话标识，请在新聊天中选择。"
	}
	scope := menu.Scope(conversationID)
	p := &service.chatPicker
	p.mu.Lock()
	defer p.mu.Unlock()
	if command[1] == "默认" {
		if err := settings.SetGrokBuildChatModel(scope, ""); err != nil {
			return pickerHeader + "  " + err.Error()
		}
		delete(p.offered, scope)
		return pickerHeader + "  已恢复默认选择，仅影响当前对话。"
	}
	if len(models) == 0 {
		return pickerHeader + "  请先在助手中启用本地模型。"
	}
	ids := make([]string, len(models))
	for i, m := range models {
		ids[i] = m.ID
	}
	if command[1] != "" {
		index, _ := strconv.Atoi(command[1])
		if !slices.Equal(ids, p.offered[scope]) || index < 1 || index > len(ids) {
			return pickerHeader + "  编号无效或模型列表已更新，请重新发送 `选模型`。"
		}
		if err := settings.SetGrokBuildChatModel(scope, ids[index-1]); err != nil {
			return pickerHeader + "  " + err.Error()
		}
		return fmt.Sprintf("%s  当前对话从下一条消息起使用 `%s`。发送 `选模型 默认` 可恢复。", pickerHeader, pickerLabel(models[index-1]))
	}
	if p.offered == nil {
		p.offered = make(map[legacyruntime.GrokBuildScope][]string)
	}
	if _, exists := p.offered[scope]; !exists && len(p.offered) >= 512 {
		return pickerHeader + "  选模会话已满，请在不再使用的对话中发送 `选模型 默认`。"
	}
	p.offered[scope] = ids
	var list strings.Builder
	list.WriteString(pickerHeader + "  ·  仅当前对话\n\n")
	for i, m := range models {
		fmt.Fprintf(&list, "- `选模型 %d`　`%s`", i+1, pickerLabel(m))
		if m.ID == current {
			list.WriteString("  **当前**")
		}
		list.WriteByte('\n')
	}
	list.WriteString("\n发送对应指令切换，或发送 `选模型 默认` 恢复默认选择。")
	return list.String()
}

// 客户端会把选模菜单作为历史消息带回，避免将本地模型列表转发给供应商。
func withoutChatPickerHistory(messages []modeladapter.Message) []modeladapter.Message {
	var filtered []modeladapter.Message
	start := 0
	for i, msg := range messages {
		if msg.Role != "assistant" || !strings.HasPrefix(msg.Content, pickerHeader+"  ") || len(msg.ToolCalls) != 0 {
			continue
		}
		end := i
		if i > start && parsePickerCommand(pickerUserText(messages[i-1])) != nil {
			end--
		} else if !strings.HasPrefix(msg.Content, pickerHeader+"  ·  仅当前对话") && !strings.HasPrefix(msg.Content, pickerHeader+"  当前对话从下一条消息起使用") {
			continue
		}
		filtered = append(filtered, messages[start:end]...)
		start = i + 1
	}
	if start == 0 {
		return messages
	}
	return append(filtered, messages[start:]...)
}
