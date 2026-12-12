package client

import (
	"context"
	"errors"

	"cursor/internal/backend/server/config"
	local "cursor/internal/runtime"
)

func (s *ProxyService) grokPickerManager() *config.Manager {
	proxy, host := s.currentProxy(), s.currentBackendHost()
	if proxy == nil || !proxy.IsRunning() || host == nil || !host.IsRunning() {
		return nil
	}
	return host.ConfigManager()
}

func (s *ProxyService) GrokBuildMenu(chat string) local.GrokBuildMenu {
	if cfg := s.grokPickerManager(); cfg != nil {
		return cfg.GrokBuildMenu(chat)
	}
	return local.GrokBuildMenu{}
}

func (s *ProxyService) ChooseGrokBuildModel(ctx context.Context, scope local.GrokBuildScope, choice local.GrokBuildChoice) error {
	s.lifecycleMu.Lock()
	defer s.lifecycleMu.Unlock()
	if err := ctx.Err(); err != nil {
		return err
	}
	cfg := s.grokPickerManager()
	if cfg == nil {
		return errors.New("本地服务未运行")
	}
	if scope.Chat != "" {
		return cfg.SetGrokBuildChatChoice(scope, choice)
	}
	saved, err := cfg.SetGrokBuildDefaultChoice(ctx, scope.Profile, choice)
	if err == nil {
		s.emitUserConfigChanged(saved)
	}
	return err
}
