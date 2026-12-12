package config

import (
	"context"
	"errors"
	"strings"

	local "cursor/internal/runtime"
)

func (r RoutingConfig) localGrokProfile() bool {
	return r.Mode == "local" && r.GrokBuildProfile == "local"
}

func (r RoutingConfig) grokDefaultID() string {
	if r.localGrokProfile() {
		return r.GrokBuildLocalModelID
	}
	return r.GrokBuildModelID
}

func (r RoutingConfig) grokPolicyLimit() string {
	if r.Policy.Enabled {
		return r.Policy.MaximumThinkingEffort
	}
	return ""
}

// 原生目录只操作快照。按渠道和策略限制可选的推理强度，本地资料另按默认模型排序。
func (manager *Manager) ResolveModelAdapters(ctx context.Context, grokBuild bool) ([]local.ModelAdapterConfig, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	cfg := manager.Current()
	adapters := cfg.runtimeSnapshot().ModelAdapters
	if !grokBuild {
		return adapters, nil
	}
	for i, a := range adapters {
		if a.Source == local.ModelSourceThirdParty {
			adapters[i] = a.ForGrokPicker(cfg.Routing.grokPolicyLimit())
		}
	}
	if !cfg.Routing.localGrokProfile() {
		return adapters, nil
	}
	out := adapters[:0]
	for _, a := range adapters {
		if a.Disabled || a.ID == "" || a.Source != local.ModelSourceThirdParty {
			continue
		}
		out = append(out, a)
		if a.ID == cfg.Routing.GrokBuildLocalModelID {
			copy(out[1:], out[:len(out)-1])
			out[0] = a
		}
	}
	return out, nil
}

func grokMenu(cfg Config) local.GrokBuildMenu {
	route := cfg.Routing
	if route.Mode != "local" || (!route.localGrokProfile() && !route.GrokBuildChatPicker) {
		return local.GrokBuildMenu{}
	}
	menu := local.GrokBuildMenu{Enabled: true, Profile: route.GrokBuildProfile, DefaultID: route.grokDefaultID(), DefaultEffort: route.GrokBuildEffort}
	if route.localGrokProfile() {
		menu.DefaultEffort = route.GrokBuildLocalEffort
	}
	for _, a := range cfg.ModelAdapters {
		if a.Disabled || a.ID == "" || a.Source != local.ModelSourceThirdParty {
			continue
		}
		efforts := local.ModelAdapterConfig{
			Type: a.Type, ReasoningEffort: a.ReasoningEffort,
			AnthropicThinkingEffort: a.AnthropicThinkingEffort, CustomThinkingEfforts: a.CustomThinkingEfforts,
		}.ForGrokPicker(route.grokPolicyLimit())
		menu.Models = append(menu.Models, local.GrokBuildModel{
			ID: a.ID, Name: a.DisplayName, Model: a.ModelID, GroupName: a.GroupName,
			Effort: efforts.DefaultThinkingEffort(), Efforts: efforts.ThinkingEffortValues(),
		})
	}
	return menu
}

func (manager *Manager) GrokBuildMenu(conversationID string) local.GrokBuildMenu {
	menu := grokMenu(manager.Current())
	if menu.Enabled && conversationID != "" {
		manager.grokMu.RLock()
		selected := manager.grokChats[menu.Scope(conversationID)]
		menu.OverrideID, menu.OverrideEffort = selected.ID, selected.Effort
		manager.grokMu.RUnlock()
	}
	return menu
}

var errGrokSelection = errors.New("选模方式或可用渠道已变更，请重新选择")

// 输入框按钮和对话指令共用会话选择，不将会话标识写入配置。
func (manager *Manager) SetGrokBuildChatModel(scope local.GrokBuildScope, modelID string) error {
	return manager.SetGrokBuildChatChoice(scope, local.GrokBuildChoice{ID: modelID})
}

func (manager *Manager) SetGrokBuildChatChoice(scope local.GrokBuildScope, choice local.GrokBuildChoice) error {
	if strings.TrimSpace(scope.Chat) == "" || len(scope.Chat) > 512 {
		return errors.New("当前对话标识无效")
	}
	manager.saveMu.Lock()
	defer manager.saveMu.Unlock()
	menu := grokMenu(manager.Current())
	if menu.Profile != scope.Profile || !menu.Accepts(choice) {
		return errGrokSelection
	}
	manager.grokMu.Lock()
	defer manager.grokMu.Unlock()
	if choice.ID == "" {
		delete(manager.grokChats, scope)
		return nil
	}
	if manager.grokChats == nil {
		manager.grokChats = make(map[local.GrokBuildScope]local.GrokBuildChoice)
	}
	if _, exists := manager.grokChats[scope]; !exists && len(manager.grokChats) >= 512 {
		return errors.New("选模会话已满，请先恢复其他对话的默认模型")
	}
	manager.grokChats[scope] = choice
	return nil
}

// 只有用户在标注为默认模型的菜单中选择时才写配置，不覆盖并发修改的其他字段。
func (manager *Manager) SetGrokBuildDefaultModel(ctx context.Context, profile, modelID string) (Config, error) {
	return manager.SetGrokBuildDefaultChoice(ctx, profile, local.GrokBuildChoice{ID: modelID})
}

func (manager *Manager) SetGrokBuildDefaultChoice(ctx context.Context, profile string, choice local.GrokBuildChoice) (Config, error) {
	manager.saveMu.Lock()
	defer manager.saveMu.Unlock()
	cfg := manager.Current()
	menu := grokMenu(cfg)
	if profile != menu.Profile || !menu.Accepts(choice) {
		return Config{}, errGrokSelection
	}
	if menu.DefaultID == choice.ID && menu.DefaultEffort == choice.Effort {
		return cfg, nil
	}
	if cfg.Routing.localGrokProfile() {
		cfg.Routing.GrokBuildLocalModelID, cfg.Routing.GrokBuildLocalEffort = choice.ID, choice.Effort
	} else {
		cfg.Routing.GrokBuildModelID, cfg.Routing.GrokBuildEffort = choice.ID, choice.Effort
	}
	return manager.saveLocked(ctx, cfg)
}
