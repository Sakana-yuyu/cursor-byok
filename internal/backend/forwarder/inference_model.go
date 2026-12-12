package forwarder

import (
	"context"
	"errors"
	"slices"
	"strings"

	"connectrpc.com/connect"
	"google.golang.org/protobuf/proto"

	"cursor/gen/agentv1"
	ai "cursor/gen/aiserverv1"
	"cursor/internal/modelcontext"
	legacyruntime "cursor/internal/runtime"
)

// 握手只持有模型元数据。密钥和上游地址由发起真实调用时的渠道路由器管理。
type inferenceModel struct {
	requested                       *ai.InferenceRequestedModel
	name, provider, effort          string
	window, requestedWindow, output int
	pinned                          bool
	pickerOnly                      bool
	subagents                       *ai.RunInferenceSubagentModelConfig
	subagentRequests                map[string]*ai.InferenceRequestedModel
}

type modelDescriber interface {
	DescribeModel(string) (*legacyruntime.ResolvedChannel, error)
}

func (service *Service) grokBuildSelection() string {
	if service == nil {
		return ""
	}
	if settings, ok := service.resolver.(interface{ GrokBuildModelID() string }); ok {
		return settings.GrokBuildModelID()
	}
	return ""
}

func (service *Service) rootInferenceModel(ctx context.Context, requested *ai.InferenceRequestedModel) (inferenceModel, error) {
	return service.chatInferenceModel(ctx, requested, "")
}

func (service *Service) chatInferenceModel(ctx context.Context, requested *ai.InferenceRequestedModel, conversationID string) (inferenceModel, error) {
	if selected := service.chatModelBinding(conversationID, requested.GetModelId()); selected != nil {
		model, err := service.resolveInferenceModel(ctx, selected, true)
		if conversationID != "" && connect.CodeOf(err) == connect.CodeNotFound {
			// 已选渠道被停用时仅借用可用模型的握手信息，允许用户重新选模，禁止将问题交给其他渠道。
			if models := service.chatMenu(conversationID).Models; len(models) > 0 {
				model, err = service.resolveInferenceModel(ctx, &ai.InferenceRequestedModel{ModelId: models[0].ID}, true)
				model.pickerOnly = true
			}
		}
		return model, err
	}
	return service.resolveInferenceModel(ctx, requested, false)
}

func (service *Service) resolveInferenceModel(ctx context.Context, model *ai.InferenceRequestedModel, pinned bool) (inferenceModel, error) {
	if service.resolver == nil {
		return inferenceModel{}, connect.NewError(connect.CodeUnavailable, errors.New("模型服务尚未启动"))
	}
	ref := firstNonEmpty(strings.TrimSpace(model.GetModelId()), "default")
	lookup := func(id string) (*legacyruntime.ResolvedChannel, error) {
		if reader, ok := service.resolver.(modelDescriber); ok {
			return reader.DescribeModel(id)
		}
		return service.resolver.SelectChannelForModel(ctx, id)
	}
	channel, err := lookup(ref)
	if pinned && (err != nil || channel == nil || channel.ID != ref || channel.Source != legacyruntime.ModelSourceThirdParty) {
		return inferenceModel{}, connect.NewError(connect.CodeNotFound, errors.New("指定的本地模型不可用，请在助手中重新选择 Grok Build 本地模型"))
	}
	// 带冒号的原始模型名优先，只有找不到时才按菜单展开值解析。
	selected := &agentv1.RequestedModel{ModelId: ref}
	if err != nil || channel == nil {
		id, _, _, parseErr := parseRuntimeModelVariantString(ref)
		if parseErr == nil && id != "" && id != ref {
			channel, err = lookup(id)
			selected.IsVariantStringRepresentation = true
			ref = id
		}
	}
	if err != nil || channel == nil {
		return inferenceModel{}, connect.NewError(connect.CodeNotFound, errors.New("所选本地模型不可用，请检查渠道是否启用"))
	}
	for _, p := range model.GetParameters() {
		selected.Parameters = append(selected.Parameters, &agentv1.RequestedModel_ModelParameterValue{Id: p.GetId(), Value: p.GetValue()})
	}
	requested, err := parseRequestedContextWindowTokens(selected)
	if err != nil {
		return inferenceModel{}, connect.NewError(connect.CodeInvalidArgument, errors.New("模型上下文档位无效"))
	}
	budget := modelcontext.ResolveContextBudget(modelcontext.ContextBudgetInput{ModelID: channel.Model, ConfiguredTokens: channel.ContextWindowTokens, RequestedTokens: requested})
	effort := extractRuntimeThinkingEffortFromRequestedModel(selected)
	output := channel.MaxTokens
	if channel.Provider == "anthropic" {
		effort = firstNonEmpty(effort, channel.AnthropicThinkingEffort)
		output = channel.AnthropicMaxTokens
	}
	if limit := modelcontext.MaxOutputTokens(channel.Model); limit > 0 && (output == 0 || limit < output) {
		output = limit
	}
	resolved := &ai.InferenceRequestedModel{ModelId: firstNonEmpty(channel.ID, ref), MaxMode: model.GetMaxMode(), Parameters: model.GetParameters()}
	return inferenceModel{requested: resolved, name: channel.Model, provider: channel.Provider, effort: firstNonEmpty(effort, channel.ReasoningEffort), window: budget.EffectiveTokens, requestedWindow: requested, output: output, pinned: pinned}, nil
}

func (service *Service) inferenceUserRules() ([]*agentv1.CursorRule, error) {
	records, err := service.rules.List()
	if err != nil {
		return nil, connect.NewError(connect.CodeInternal, errors.New("读取本地用户规则失败，请检查规则目录"))
	}
	// 与已有本地会话按同一文件名顺序组装，避免更新时间改变提示词前缀。
	slices.SortFunc(records, func(a, b UserRuleRecord) int { return strings.Compare(a.Filename, b.Filename) })
	rules := make([]*agentv1.CursorRule, 0, len(records))
	for _, r := range records {
		rules = append(rules, &agentv1.CursorRule{
			FullPath: r.Filename, Content: r.Knowledge,
			Source: agentv1.CursorRuleSource_CURSOR_RULE_SOURCE_USER, IsSavedUserRule: proto.Bool(true),
		})
	}
	return guardCursorRules(rules), nil
}

// 客户端收到 featureFlags 会整体替换本地默认值，需要保留原有的子任务、终端与循环检测能力。
func inferenceFeatureFlags() map[string]*ai.RunInferenceFlagValue {
	flags := map[string]*ai.RunInferenceFlagValue{
		"dynamicToolProfile":            {Value: &ai.RunInferenceFlagValue_StringValue{StringValue: "all-static"}},
		"outputNotificationLimit":       {Value: &ai.RunInferenceFlagValue_NumberValue{NumberValue: 1000}},
		"disableBackgroundTaskFollowUp": {Value: &ai.RunInferenceFlagValue_BoolValue{BoolValue: false}},
	}
	for _, key := range []string{
		"closeStdin", "enableAwaitForSubagents", "enableBackgroundTaskProgress", "enableBoundedSubagentAwait",
		"enableDebugSubagent", "enableEmptyResponseRetry", "enableExploreSubagent", "enableReadToolNegativeOffset",
		"enableSandboxSharedBuildCache", "nalLoopDetection", "subagentSupportInterrupt", "useClientSideSubagent",
	} {
		flags[key] = &ai.RunInferenceFlagValue{Value: &ai.RunInferenceFlagValue_BoolValue{BoolValue: true}}
	}
	return flags
}

func (model inferenceModel) ready() *ai.RunInferenceRunReady {
	vendor := model.provider
	switch vendor {
	case "gemini":
		vendor = "google"
	case "anthropic", "openai", "google":
	default:
		vendor = "openai"
	}
	meta := &ai.RunInferencePromptModelMetadata{
		SubagentModelConfig: model.subagents,
		Vendor:              vendor, PromptVersion: "latest", Persona: "anonymous", AgentTokenLimit: proto.Int32(int32(model.window)),
		EnableLineNumbers: true, AskQuestionConfig: &ai.RunInferenceAskQuestionConfig{ToolName: "AskQuestion"},
		FeatureFlags: inferenceFeatureFlags(),
	}
	if model.effort != "" && model.effort != "disabled" {
		meta.ReasoningEffort = proto.String(model.effort)
	}
	modes := []string{"agent", "chat", "plan", "debug", "triage", "multitask"}
	for _, mode := range modes {
		cfg := &ai.RunInferenceAgentModeConfig{ModeId: mode, EnableAskQuestionTool: true}
		for _, target := range []string{"agent", "chat", "plan", "debug"} {
			if mode == target {
				continue
			}
			if cfg.SwitchModeToolConfig == nil {
				cfg.SwitchModeToolConfig = &ai.RunInferenceSwitchModeToolConfig{}
			}
			cfg.SwitchModeToolConfig.TargetModes = append(cfg.SwitchModeToolConfig.TargetModes, target)
		}
		meta.AgentModeConfigs = append(meta.AgentModeConfigs, cfg)
	}
	// 客户端保管对话与工具，只协商已实现的传输选项，未声明的增量和投机请求由客户端发送全量版本。
	return &ai.RunInferenceRunReady{
		ResolvedModel: model.requested, PromptModelMetadata: meta, AcceptsClientHeartbeat: true,
		RoutedModelDisplayName: proto.String(model.name),
		AcceptsAbortedFinish:   true, AcceptsSubagentModelResolution: true, AcceptsAgentEvents: true,
		Summarization: &ai.RunInferenceSummarizationConfig{Model: model.requested, IsFallbackToMainModel: true, MaxPromptChars: inferenceTokenCount(int64(model.window) * 2)},
	}
}

func (service *Service) resolveInferenceSubagents(ctx context.Context, parent inferenceModel, r *ai.RunInferenceResolveSubagentModels) *ai.RunInferenceSubagentModelsResolved {
	result := &ai.RunInferenceSubagentModelsResolved{ResolutionId: r.GetResolutionId()}
	for _, ref := range r.GetRequestedModels() {
		item := &ai.RunInferenceResolvedSubagentModel{Requested: ref}
		if strings.TrimSpace(ref) != "" {
			if m, err := service.resolveInferenceModel(ctx, &ai.InferenceRequestedModel{ModelId: ref}, false); err == nil {
				if parent.pinned {
					m = parent
				}
				item.ResolvedSlug = proto.String(m.requested.ModelId)
				item.Policy = &ai.RunInferenceSubagentModelPolicy{Slug: m.requested.ModelId, Advertised: true, Valid: true}
			}
		}
		result.Models = append(result.Models, item)
	}
	return result
}
