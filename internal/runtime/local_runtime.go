package runtime

import (
	"encoding/json"
	"errors"
	"fmt"
	"strconv"
	"strings"

	"cursor/internal/modelchannel"
	"cursor/internal/modelcontext"
)

var (
	// ErrInvalidSystemSetting 表示当前模块中的 ErrInvalidSystemSetting 状态值。
	ErrInvalidSystemSetting = errors.New("invalid system setting")
	// ErrChannelNotAvailable 表示当前没有可用模型渠道。
	ErrChannelNotAvailable = errors.New("model channel not available")
)

const (
	// ModelSourceThirdParty 表示用户配置的第三方 API 渠道。
	ModelSourceThirdParty = "third_party"
	// ModelSourceCursorAccount 表示 cursor-byok 自己维护的 Cursor 账户授权渠道。
	ModelSourceCursorAccount = "cursor_account"

	// CredentialScopeAdapterAPIKey 表示凭据由当前模型适配器保存的 API Key 提供。
	CredentialScopeAdapterAPIKey = "adapter_api_key"
	// CredentialScopeCursorAccount 表示凭据只能由 Cursor 账户网关在转发时注入。
	CredentialScopeCursorAccount = "cursor_account"
)

func NormalizeModelSource(value string) string {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "", ModelSourceThirdParty:
		return ModelSourceThirdParty
	case ModelSourceCursorAccount:
		return ModelSourceCursorAccount
	default:
		return ""
	}
}

func NormalizeCredentialScope(source string, value string) string {
	if NormalizeModelSource(source) == ModelSourceCursorAccount {
		return CredentialScopeCursorAccount
	}
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "", CredentialScopeAdapterAPIKey:
		return CredentialScopeAdapterAPIKey
	default:
		return ""
	}
}

type ModelPricing struct {
	Input      *float64 `json:"input,omitempty"`
	Output     *float64 `json:"output,omitempty"`
	CacheRead  *float64 `json:"cacheRead,omitempty"`
	CacheWrite *float64 `json:"cacheWrite,omitempty"`
	Currency   string   `json:"currency,omitempty"`
	Known      bool     `json:"known"`
	Source     string   `json:"source,omitempty"`
}

// ModelAdapterConfig 定义了当前模块中的 ModelAdapterConfig 类型。
type ModelAdapterConfig struct {
	ID string `json:"id,omitempty"`
	// Source 表示模型请求的凭据和执行来源。缺省值兼容为 third_party。
	Source string `json:"source,omitempty"`
	// CredentialScope 表示真实凭据只能在哪个边界被注入。
	CredentialScope string `json:"credentialScope,omitempty"`
	// DisplayName 表示当前声明中的 DisplayName。
	DisplayName string `json:"displayName"`
	// GroupName 表示模型渠道所属的用户可编辑分组名称。
	GroupName string `json:"groupName,omitempty"`
	// Type 表示当前声明中的 Type。
	Type string `json:"type"`
	// SupplierID 表示品牌供应商标识，仅用于模板和展示。
	SupplierID string `json:"supplierID,omitempty"`
	// ProtocolMode 表示协议选择模式：auto 或 fixed。
	ProtocolMode string `json:"protocolMode,omitempty"`
	// ProtocolGroup 表示最终模型请求协议分组。
	ProtocolGroup string `json:"protocolGroup,omitempty"`
	// BaseURL 表示当前声明中的 BaseURL。
	BaseURL string `json:"baseURL"`
	// APIKey 表示当前声明中的 APIKey。
	APIKey string `json:"apiKey"`
	// TooltipData 表示当前声明中的 TooltipData。
	TooltipData string `json:"tooltipData"`
	// ModelID 表示当前声明中的 ModelID。
	ModelID string `json:"modelID"`
	// ReasoningEffort 表示当前声明中的 ReasoningEffort。
	ReasoningEffort string `json:"reasoningEffort"`
	// CustomThinkingEfforts 表示该渠道额外接受的自定义思考档位（厂商原生枚举值）。
	// 仅 openai 渠道生效：档位出现在客户端 Effort 列表，运行时原样透传上游。
	CustomThinkingEfforts []string `json:"customThinkingEfforts,omitempty"`
	// 仅作用于 Grok Build 的目录副本，不改变供应商配置。
	PickerEffortLimit string `json:"-"`
	// OpenAIEndpoint 表示 OpenAI 兼容适配器使用的 API 端点。
	OpenAIEndpoint string `json:"openAIEndpoint"`
	// OpenAIRequestGroup 表示 OpenAI 兼容适配器使用的请求分组。
	OpenAIRequestGroup string `json:"openAIRequestGroup,omitempty"`
	// OpenAIExtraParamsEnabled 表示是否启用 OpenAI 额外请求参数。
	OpenAIExtraParamsEnabled bool `json:"openAIExtraParamsEnabled"`
	// OpenAIExtraParamsJSON 表示 OpenAI 额外请求参数 JSON 对象。
	OpenAIExtraParamsJSON string `json:"openAIExtraParamsJSON"`
	// CustomHeadersEnabled 表示是否启用自定义请求头。
	CustomHeadersEnabled bool `json:"customHeadersEnabled"`
	// CustomHeadersJSON 表示自定义请求头 JSON 对象。
	CustomHeadersJSON string `json:"customHeadersJSON"`
	// AnthropicExtraParamsEnabled 表示是否启用 Anthropic 额外请求参数。
	AnthropicExtraParamsEnabled bool `json:"anthropicExtraParamsEnabled"`
	// AnthropicExtraParamsJSON 表示 Anthropic 额外请求参数 JSON 对象。
	AnthropicExtraParamsJSON string `json:"anthropicExtraParamsJSON"`
	// AnthropicAuthMode controls generated Messages authentication headers.
	AnthropicAuthMode string `json:"anthropicAuthMode,omitempty"`
	// ContextWindowTokens 表示当前声明中的 ContextWindowTokens。
	ContextWindowTokens int `json:"contextWindowTokens"`
	// MaxCompletionTokens 表示当前声明中的 MaxCompletionTokens。
	MaxCompletionTokens int `json:"maxCompletionTokens"`
	// AnthropicMaxTokens 表示当前声明中的 AnthropicMaxTokens。
	AnthropicMaxTokens int `json:"anthropicMaxTokens"`
	// AnthropicThinkingEffort 表示 Anthropic adaptive thinking 的 output_config.effort。
	AnthropicThinkingEffort string `json:"anthropicThinkingEffort,omitempty"`
	// ThinkingBudgetTokens 表示当前声明中的 ThinkingBudgetTokens。
	ThinkingBudgetTokens int `json:"thinkingBudgetTokens"`
	// Pricing 表示该模型的可选明确价格。
	Pricing *ModelPricing `json:"pricing,omitempty"`
	// FastMode 表示 OpenAI/GPT 是否请求 priority service tier。
	FastMode bool `json:"fastMode,omitempty"`
	// OpenAIServiceTier 表示显式 OpenAI service tier。
	OpenAIServiceTier string `json:"openAIServiceTier,omitempty"`
	// Disabled 表示渠道已停用：不出现在客户端模型列表，也不参与请求路由。
	Disabled bool `json:"disabled,omitempty"`
}

// RuntimeConfigSnapshot 定义了当前模块中的 RuntimeConfigSnapshot 类型。
type RuntimeConfigSnapshot struct {
	// ObservabilityLogEnabled 表示当前声明中的 ObservabilityLogEnabled。
	ObservabilityLogEnabled bool
	// ProviderStreamIdleTimeout 表示 provider 流式响应无有效内容时的空闲超时，单位秒。
	ProviderStreamIdleTimeout int
	// ModelAdapters 表示当前声明中的 ModelAdapters。
	ModelAdapters []ModelAdapterConfig
}

// NormalizeModelAdapterConfigs 用于处理与 NormalizeModelAdapterConfigs 相关的逻辑。
func NormalizeModelAdapterConfigs(input []ModelAdapterConfig) ([]ModelAdapterConfig, error) {
	if len(input) == 0 {
		return []ModelAdapterConfig{}, nil
	}

	normalized := make([]ModelAdapterConfig, 0, len(input))
	channelIndexByID := make(map[string]int, len(input))
	// 旧运行时也必须拒绝不同来源或不同连接复用同一渠道 ID。否则按 ID
	// 解析时会把账户模型和第三方模型混成同一个候选渠道，破坏来源隔离。
	identityByAdapterID := make(map[string]string, len(input))
	explicitIDByIdentity := make(map[string]string, len(input))
	for _, item := range input {
		source := NormalizeModelSource(item.Source)
		if source == "" {
			return nil, errors.New("模型适配器 source 仅支持 third_party 或 cursor_account")
		}
		credentialScope := NormalizeCredentialScope(source, item.CredentialScope)
		if credentialScope == "" {
			return nil, errors.New("模型适配器 credentialScope 与 source 不匹配")
		}
		if source == ModelSourceCursorAccount {
			if strings.TrimSpace(item.BaseURL) != "" || strings.TrimSpace(item.APIKey) != "" || item.CustomHeadersEnabled || strings.TrimSpace(item.CustomHeadersJSON) != "" {
				return nil, errors.New("Cursor 账户模型不能配置第三方接口地址、API Key 或自定义请求头")
			}
			next := ModelAdapterConfig{
				Source:              source,
				CredentialScope:     credentialScope,
				DisplayName:         strings.TrimSpace(item.DisplayName),
				GroupName:           strings.TrimSpace(item.GroupName),
				Type:                ModelSourceCursorAccount,
				TooltipData:         strings.TrimSpace(item.TooltipData),
				ModelID:             strings.TrimSpace(item.ModelID),
				ContextWindowTokens: modelcontext.Resolve(item.ModelID, normalizeMaxCompletionTokens(item.ContextWindowTokens)),
				MaxCompletionTokens: normalizeMaxCompletionTokens(item.MaxCompletionTokens),
				Pricing:             item.Pricing,
			}
			if next.TooltipData == "" {
				next.TooltipData = "Cursor 账户模型"
			}
			if next.DisplayName == "" || next.ModelID == "" {
				return nil, errors.New("Cursor 账户模型 displayName 和 modelID 不能为空")
			}
			// 账户身份与 server/config 的 modelAdapterConfigIdentity 保持一致：
			// 来源哈希 + GroupName，避免两侧对同一份配置算出不同的身份域；
			// 去重与显式 id 冲突检测同样对齐 server 侧行为。
			identity := modelAdapterIdentity(next) + "\n" + strings.TrimSpace(next.GroupName)
			explicitID := strings.TrimSpace(item.ID)
			next.ID = explicitID
			if next.ID == "" {
				next.ID = identity
			}
			if ownerIdentity, exists := identityByAdapterID[next.ID]; exists && ownerIdentity != identity {
				return nil, errors.New("模型适配器 id 不能被不同模型配置重复使用")
			}
			if existingIndex, exists := channelIndexByID[identity]; exists {
				if explicitID != "" {
					existing := normalized[existingIndex]
					if previousExplicitID := explicitIDByIdentity[identity]; previousExplicitID != "" && previousExplicitID != explicitID {
						return nil, errors.New("相同模型连接不能配置不同的持久化 id")
					}
					if existing.ID != explicitID {
						delete(identityByAdapterID, existing.ID)
						existing.ID = explicitID
						identityByAdapterID[explicitID] = identity
						explicitIDByIdentity[identity] = explicitID
						normalized[existingIndex] = existing
					}
				}
				continue
			}
			channelIndexByID[identity] = len(normalized)
			identityByAdapterID[next.ID] = identity
			if explicitID != "" {
				explicitIDByIdentity[identity] = explicitID
			}
			normalized = append(normalized, next)
			continue
		}
		baseURL, err := modelchannel.NormalizeBaseURL(item.BaseURL)
		if err != nil {
			return nil, err
		}
		nextType := normalizeModelAdapterType(item.Type)
		// 自定义思考档位仅 openai 渠道生效（reasoning_effort 原样透传）；运行时
		// 侧做静默归一化，非法项丢弃，避免存量脏配置阻断启动。
		customThinkingEfforts := modelcontext.NormalizeCustomThinkingEfforts(item.CustomThinkingEfforts)
		if nextType != "openai" {
			customThinkingEfforts = nil
		}
		protocolMode := modelchannel.NormalizeProtocolMode(item.ProtocolMode)
		protocolGroup := modelchannel.ResolveProtocolGroup(protocolMode, nextType, item.ModelID, baseURL, item.OpenAIEndpoint, firstNonEmptyProtocolGroup(item.ProtocolGroup, item.OpenAIRequestGroup))
		openAIEndpoint := modelchannel.NormalizeOpenAIEndpoint(nextType, item.OpenAIEndpoint)
		if nextType == "openai" && openAIEndpoint != modelchannel.OpenAIEndpointCustom {
			openAIEndpoint = modelchannel.OpenAIEndpointForProtocolGroup(protocolGroup, openAIEndpoint)
		}
		next := ModelAdapterConfig{
			Source:          source,
			CredentialScope: credentialScope,
			DisplayName:     strings.TrimSpace(item.DisplayName),
			GroupName:       strings.TrimSpace(item.GroupName),
			Type:            nextType,
			SupplierID:      strings.TrimSpace(item.SupplierID),
			ProtocolMode:    protocolMode,

			ProtocolGroup:         protocolGroup,
			BaseURL:               baseURL,
			APIKey:                strings.TrimSpace(item.APIKey),
			TooltipData:           strings.TrimSpace(item.TooltipData),
			ModelID:               strings.TrimSpace(item.ModelID),
			ReasoningEffort:       normalizeReasoningEffortWithCustom(item.ReasoningEffort, customThinkingEfforts),
			CustomThinkingEfforts: customThinkingEfforts,
			OpenAIEndpoint:        openAIEndpoint,
			OpenAIRequestGroup:    modelchannel.NormalizeOpenAIRequestGroup(nextType, openAIEndpoint, protocolGroup),
			ContextWindowTokens:   modelcontext.Resolve(item.ModelID, normalizeMaxCompletionTokens(item.ContextWindowTokens)),
			MaxCompletionTokens:   normalizeMaxCompletionTokens(item.MaxCompletionTokens),
			AnthropicAuthMode:     modelchannel.NormalizeAnthropicAuthMode(item.AnthropicAuthMode),
			AnthropicMaxTokens:    normalizeMaxCompletionTokens(item.AnthropicMaxTokens),
			ThinkingBudgetTokens:  normalizeMaxCompletionTokens(item.ThinkingBudgetTokens),
			Pricing:               item.Pricing,
			FastMode:              item.FastMode,
			OpenAIServiceTier:     strings.TrimSpace(item.OpenAIServiceTier),
		}
		if next.Type == "openai" {
			next.OpenAIExtraParamsEnabled = item.OpenAIExtraParamsEnabled
			next.OpenAIExtraParamsJSON = strings.TrimSpace(item.OpenAIExtraParamsJSON)
		} else if next.Type == "anthropic" {
			next.AnthropicThinkingEffort = normalizeAnthropicThinkingEffort(item.AnthropicThinkingEffort)
			next.AnthropicExtraParamsEnabled = item.AnthropicExtraParamsEnabled
			next.AnthropicExtraParamsJSON = strings.TrimSpace(item.AnthropicExtraParamsJSON)
		}
		next.CustomHeadersEnabled = item.CustomHeadersEnabled
		next.CustomHeadersJSON = strings.TrimSpace(item.CustomHeadersJSON)
		switch {
		case next.DisplayName == "":
			return nil, errors.New("模型适配器 displayName 不能为空")
		case next.Type == "":
			return nil, errors.New("模型适配器 type 仅支持 openai、anthropic 或 gemini")
		case next.APIKey == "":
			return nil, errors.New("模型适配器 apiKey 不能为空")
		case next.TooltipData == "":
			return nil, errors.New("模型适配器 tooltipData 不能为空")
		case next.ModelID == "":
			return nil, errors.New("模型适配器 modelID 不能为空")
		case next.ProtocolMode == "":
			return nil, errors.New("模型适配器 protocolMode 仅支持 auto 或 fixed")
		case next.ProtocolGroup == "":
			return nil, errors.New("模型适配器 protocolGroup 与 provider 不匹配")
		case next.Type == "openai" && next.ReasoningEffort == "":
			return nil, errors.New("模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max")
		case next.Type == "gemini" && next.ReasoningEffort == "":
			return nil, errors.New("模型适配器 reasoningEffort 仅支持 low、medium、high、xhigh、max")
		case next.Type == "openai" && next.OpenAIEndpoint == "":
			return nil, errors.New("模型适配器 openAIEndpoint 仅支持 /v1/responses 或 /v1/chat/completions")
		case next.Type == "openai" && next.OpenAIRequestGroup == "":
			return nil, errors.New("模型适配器 openAIRequestGroup 仅支持 responses、chat_completions、chat_completions_compat")
		case next.Type == "openai" && next.OpenAIExtraParamsEnabled:
			if err := validateJSONMap(next.OpenAIExtraParamsJSON, "openAIExtraParamsJSON"); err != nil {
				return nil, err
			}
		case next.CustomHeadersEnabled:
			if err := validateHeadersJSON(next.CustomHeadersJSON); err != nil {
				return nil, err
			}
		case next.AnthropicAuthMode == "":
			return nil, errors.New("模型适配器 anthropicAuthMode 仅支持 legacy_dual、auto、x_api_key 或 bearer")
		case next.Type == "anthropic" && next.AnthropicExtraParamsEnabled:
			if err := validateJSONMap(next.AnthropicExtraParamsJSON, "anthropicExtraParamsJSON"); err != nil {
				return nil, err
			}
		case next.Type == "anthropic" && next.AnthropicThinkingEffort == "":
			return nil, errors.New("模型适配器 anthropicThinkingEffort 仅支持 low、medium、high、xhigh、max")
		}
		next.ID = modelAdapterIdentity(next) + "\n" + strings.TrimSpace(next.GroupName)
		if next.AnthropicAuthMode != modelchannel.AnthropicAuthModeLegacyDual {
			next.ID += "-auth-" + next.AnthropicAuthMode
		}
		dedupeKey := strings.Join([]string{modelAdapterIdentity(next), strings.TrimSpace(next.ProtocolMode), strings.TrimSpace(next.ProtocolGroup), strings.TrimSpace(next.AnthropicAuthMode), strconv.FormatBool(next.CustomHeadersEnabled), strings.TrimSpace(next.CustomHeadersJSON)}, "\n")
		// 身份注册用 dedupeKey（含协议字段），与 server/config 的
		// modelAdapterConfigDedupeIdentity 语义对齐：同一连接配不同协议族时
		// 自动生成的 ID 相同但身份不同，必须在归一化阶段报错，而不是把
		// 两条不同协议的适配器以重复 ID 输出。
		if ownerIdentity, exists := identityByAdapterID[next.ID]; exists && ownerIdentity != dedupeKey {
			return nil, errors.New("模型适配器 id 不能被不同模型配置重复使用")
		}
		if existingIndex, exists := channelIndexByID[dedupeKey]; exists {
			existing := normalized[existingIndex]
			if existing.GroupName == "" {
				existing.GroupName = next.GroupName
			}
			if existing.TooltipData == "" {
				existing.TooltipData = next.TooltipData
			}
			if existing.ContextWindowTokens <= 0 {
				existing.ContextWindowTokens = next.ContextWindowTokens
			}
			if existing.Pricing == nil {
				existing.Pricing = next.Pricing
			}
			normalized[existingIndex] = existing
			continue
		}
		channelIndexByID[dedupeKey] = len(normalized)
		identityByAdapterID[next.ID] = dedupeKey
		normalized = append(normalized, next)
	}
	return normalized, nil
}

func modelAdapterIdentity(adapter ModelAdapterConfig) string {
	return modelchannel.BuildSourcedChannelID(
		adapter.Source,
		adapter.BaseURL,
		adapter.ModelID,
		adapter.APIKey,
		adapter.DisplayName,
		adapter.OpenAIEndpoint,
	)
}

func firstNonEmptyProtocolGroup(values ...string) string {
	for _, value := range values {
		if trimmed := strings.TrimSpace(value); trimmed != "" {
			return trimmed
		}
	}
	return ""
}

func validateJSONMap(value string, fieldName string) error {
	text := strings.TrimSpace(value)
	if text == "" {
		return fmt.Errorf("模型适配器 %s 不能为空", fieldName)
	}
	var parsed map[string]any
	if err := json.Unmarshal([]byte(text), &parsed); err != nil {
		return fmt.Errorf("模型适配器 %s 必须是合法 JSON 对象", fieldName)
	}
	if parsed == nil {
		return fmt.Errorf("模型适配器 %s 必须是 JSON 对象", fieldName)
	}
	return nil
}

func validateHeadersJSON(value string) error {
	text := strings.TrimSpace(value)
	if err := validateJSONMap(text, "customHeadersJSON"); err != nil {
		return err
	}
	var parsed map[string]string
	if err := json.Unmarshal([]byte(text), &parsed); err != nil {
		return errors.New("模型适配器 customHeadersJSON 的值必须是字符串")
	}
	for key := range parsed {
		if strings.TrimSpace(key) == "" {
			return errors.New("模型适配器 customHeadersJSON 的请求头名称不能为空")
		}
	}
	return nil
}

func normalizeReasoningEffort(value string) string {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "", "medium":
		return "medium"
	case "low", "high", "xhigh", "max":
		return strings.ToLower(strings.TrimSpace(value))
	default:
		return ""
	}
}

// normalizeReasoningEffortWithCustom 在标准档位之外接受渠道自定义思考档位：
// 命中 custom 列表时原样（小写）保留，否则回落标准归一化。
func normalizeReasoningEffortWithCustom(value string, custom []string) string {
	if modelcontext.ContainsCustomThinkingEffort(custom, value) {
		return strings.ToLower(strings.TrimSpace(value))
	}
	return normalizeReasoningEffort(value)
}

func normalizeAnthropicThinkingEffort(value string) string {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "", "xhigh":
		return "xhigh"
	case "low", "medium", "high", "max":
		return strings.ToLower(strings.TrimSpace(value))
	default:
		return ""
	}
}

func normalizeMaxCompletionTokens(value int) int {
	if value <= 0 {
		return 0
	}
	return value
}

// normalizeModelAdapterType 用于处理与 normalizeModelAdapterType 相关的逻辑。
func normalizeModelAdapterType(value string) string {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "openai":
		return "openai"
	case "anthropic":
		return "anthropic"
	case "gemini":
		return "gemini"
	default:
		return ""
	}
}

// ResolvedChannel 表示当前选中的模型渠道。
type ResolvedChannel struct {
	// ID 表示当前声明中的 ID。
	ID string
	// Source 表示本次渠道的模型来源。
	Source string
	// CredentialScope 表示凭据注入边界。
	CredentialScope string
	// Name 表示当前声明中的 Name。
	Name string
	// GroupName 表示当前声明中的 GroupName。
	GroupName string
	// Provider 表示当前声明中的 Provider。
	Provider string
	// ProtocolMode 表示协议选择模式。
	ProtocolMode string
	// ProtocolGroup 表示最终模型请求协议分组。
	ProtocolGroup string
	// BaseURL 表示当前声明中的 BaseURL。
	BaseURL string
	// APIKey 表示当前声明中的 APIKey。
	APIKey string
	// Model 表示当前声明中的 Model。
	Model string
	// ContextWindowTokens 表示当前声明中的 ContextWindowTokens。
	ContextWindowTokens int
	// MaxTokens 表示当前声明中的 MaxTokens。
	MaxTokens int
	// ReasoningEffort 表示当前声明中的 ReasoningEffort。
	ReasoningEffort string
	// CustomThinkingEfforts 表示该渠道的自定义思考档位列表（仅 openai 渠道非空）。
	CustomThinkingEfforts []string
	// OpenAIEndpoint 表示 OpenAI 兼容适配器使用的 API 端点。
	OpenAIEndpoint string
	// OpenAIRequestGroup 表示 OpenAI 兼容适配器使用的请求分组。
	OpenAIRequestGroup string
	// OpenAIExtraParamsEnabled 表示是否启用 OpenAI 额外请求参数。
	OpenAIExtraParamsEnabled bool
	// OpenAIExtraParamsJSON 表示 OpenAI 额外请求参数 JSON 对象。
	OpenAIExtraParamsJSON string
	// CustomHeadersEnabled 表示是否启用自定义请求头。
	CustomHeadersEnabled bool
	// CustomHeadersJSON 表示自定义请求头 JSON 对象。
	CustomHeadersJSON string
	// AnthropicExtraParamsEnabled 表示是否启用 Anthropic 额外请求参数。
	AnthropicExtraParamsEnabled bool
	// AnthropicExtraParamsJSON 表示 Anthropic 额外请求参数 JSON 对象。
	AnthropicExtraParamsJSON string
	// AnthropicAuthMode controls generated Messages authentication headers.
	AnthropicAuthMode string
	// AnthropicMaxTokens 表示当前声明中的 AnthropicMaxTokens。
	AnthropicMaxTokens int
	// AnthropicThinkingEffort 表示 Anthropic adaptive thinking 的 output_config.effort。
	AnthropicThinkingEffort string
	// FastMode 表示 OpenAI/GPT 是否请求 priority service tier。
	FastMode bool
	// OpenAIServiceTier 表示显式 OpenAI service tier。
	OpenAIServiceTier string
	// ToolCallMode 表示工具调用协议模式：native（默认）或 xml_prompt。
	ToolCallMode string
	// ThinkingBudgetTokens 表示当前声明中的 ThinkingBudgetTokens。
	ThinkingBudgetTokens int
	// MaxConcurrencyPerKey 是单把密钥（含备用池密钥）的在途请求流上限；
	// 0 = 不限制。由每密钥并发闸门消费（modeladapter/key_lane.go）。
	MaxConcurrencyPerKey int
}
