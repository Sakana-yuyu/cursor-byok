package runtime

import (
	"slices"
	"strings"

	"cursor/internal/modelcontext"
)

func (adapter ModelAdapterConfig) ForGrokPicker(policyMaximum string) ModelAdapterConfig {
	limit := modelcontext.NormalizeStandardThinkingEffort(adapter.configuredEffort())
	policy := modelcontext.NormalizeStandardThinkingEffort(policyMaximum)
	if limit == "" {
		limit = policy
	}
	adapter.PickerEffortLimit = modelcontext.CapThinkingEffort(limit, policy)
	return adapter
}

// 原生模型目录与本地菜单只维护一份档位顺序，保留渠道声明的自定义值。
func (adapter ModelAdapterConfig) ThinkingEffortValues() []string {
	values := []string{"disabled", "low", "medium", "high", "xhigh"}
	if adapterType := strings.ToLower(strings.TrimSpace(adapter.Type)); adapterType == "openai" || adapterType == "anthropic" {
		values = append(values, "max")
	}
	// 自定义档位（仅 openai 渠道配置）插在 max 之前，语义上视为低于"最高"的
	// 厂商特殊档位；Cursor 的 Effort 下拉与变体列表都会展示并回传这些值。
	// 渠道旧默认也必须存在于枚举中（包括旧配置留下的 max / 自定义值）。
	values = insertCustomThinkingEfforts(values, adapter.CustomThinkingEfforts)
	defaultValue := adapter.DefaultThinkingEffort()
	if !slices.Contains(values, defaultValue) {
		values = append(values, defaultValue)
	}
	if adapter.PickerEffortLimit != "" {
		values = slices.DeleteFunc(values, func(value string) bool {
			return modelcontext.CapThinkingEffort(value, adapter.PickerEffortLimit) != value
		})
	}
	return values
}

// insertCustomThinkingEfforts 把自定义档位插入标准档位列表的 max 之前（无 max
// 则追加到末尾），保持既有顺序不重排。
func insertCustomThinkingEfforts(values []string, custom []string) []string {
	custom = modelcontext.NormalizeCustomThinkingEfforts(custom)
	if len(custom) == 0 {
		return values
	}
	maxIndex := -1
	for index, value := range values {
		if strings.EqualFold(strings.TrimSpace(value), "max") {
			maxIndex = index
			break
		}
	}
	if maxIndex < 0 {
		return append(append([]string{}, values...), custom...)
	}
	output := make([]string, 0, len(values)+len(custom))
	output = append(output, values[:maxIndex]...)
	output = append(output, custom...)
	output = append(output, values[maxIndex:]...)
	return output
}

func (adapter ModelAdapterConfig) DefaultThinkingEffort() string {
	return modelcontext.CapThinkingEffort(adapter.configuredEffort(), adapter.PickerEffortLimit)
}

func (adapter ModelAdapterConfig) configuredEffort() string {
	if strings.EqualFold(strings.TrimSpace(adapter.Type), "anthropic") {
		return normalizeAvailableModelThinkingEffort(adapter.AnthropicThinkingEffort, true, "xhigh")
	}
	if effort := normalizeAvailableModelThinkingEffort(adapter.ReasoningEffort, true, ""); effort != "" {
		return effort
	}
	// 渠道默认档位选了自定义档位（配置归一化原样保留）时跟随展示。
	if custom := modelcontext.NormalizeCustomThinkingEffort(adapter.ReasoningEffort); custom != "" {
		return custom
	}
	return "medium"
}

func normalizeAvailableModelThinkingEffort(raw string, allowMax bool, fallback string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "disabled", "low", "medium", "high", "xhigh":
		return strings.ToLower(strings.TrimSpace(raw))
	case "disable", "off", "none", "false", "no", "0":
		return "disabled"
	case "max":
		if allowMax {
			return "max"
		}
		return fallback
	default:
		return fallback
	}
}

func ThinkingEffortDisplayName(value string) string {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "disabled":
		return "Disabled"
	case "low":
		return "Low"
	case "medium":
		return "Medium"
	case "high":
		return "High"
	case "xhigh":
		return "Extra High"
	case "max":
		return "Max"
	default:
		return strings.TrimSpace(value)
	}
}
