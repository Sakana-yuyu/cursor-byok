package client

import (
	"os"
	"path/filepath"
	"testing"

	"cursor/internal/backend/server/config"
	local "cursor/internal/runtime"
)

func TestGrokBuildStoppedPicker(t *testing.T) {
	service := &ProxyService{}
	if service.GrokBuildMenu("example").Enabled {
		t.Fatal("服务未启动时不应显示模型")
	}
	if service.ChooseGrokBuildModel(t.Context(), service.GrokBuildMenu("").Scope("example"), local.GrokBuildChoice{ID: "x"}) == nil {
		t.Fatal("服务未启动时不能切换模型")
	}
}

func TestGrokBuildMenuSharesRunningHost(t *testing.T) {
	service, _, original := startupTestService(t, startupTestAddress(t))
	if err := os.MkdirAll(filepath.Join(os.Getenv("HOME"), ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	ctx := t.Context()
	cfg, err := service.LoadUserConfig()
	if err != nil {
		t.Fatal(err)
	}
	cfg.Routing.GrokBuildMode, cfg.Routing.GrokBuildChatPicker = "connected", true
	for _, name := range []string{"first", "second"} {
		cfg.ModelAdapters = append(cfg.ModelAdapters, config.ModelAdapterConfig{ID: name, ModelID: name, DisplayName: name, Type: "openai", BaseURL: "http://127.0.0.1:1", APIKey: "only-for-local-test", TooltipData: name})
	}
	if err := service.SaveUserConfig(cfg); err != nil {
		t.Fatal(err)
	}
	// 使用独立的临时端口，避免安装系统证书或更新应用设置。
	if err := service.ensureBackendHost(); err != nil {
		t.Fatal(err)
	}
	host := service.currentBackendHost()
	if err := host.Start(); err != nil {
		t.Fatal(err)
	}
	if err := service.ensureProxy(cfg); err != nil {
		t.Fatal(err)
	}
	if service.GrokBuildMenu("").Enabled {
		t.Fatal("代理尚未启动")
	}
	if err := service.currentProxy().Start(); err != nil {
		t.Fatal(err)
	}
	account := service.GrokBuildMenu("")
	if err := service.ChooseGrokBuildModel(ctx, account.Scope(""), local.GrokBuildChoice{ID: "second"}); err != nil {
		t.Fatal(err)
	}
	if err := service.ChooseGrokBuildModel(ctx, account.Scope("chat"), local.GrokBuildChoice{ID: "first", Effort: "low"}); err != nil {
		t.Fatal(err)
	}
	if host.ConfigManager().GrokBuildMenu("chat").CurrentChoice().Effort != "low" || host.ConfigManager().GrokBuildMenu("chat").CurrentID() != "first" || service.GrokBuildMenu("other").CurrentID() != "second" {
		t.Fatal("界面与运行中的代理选择不一致")
	}
	saved, err := service.store.Load(ctx)
	if err != nil || saved.Routing.GrokBuildModelID != "second" || saved.Routing.GrokBuildMode != "connected" || !saved.Routing.GrokBuildChatPicker {
		t.Fatal("写入默认模型时破坏了接入方式")
	}
	saved.Routing.GrokBuildProfile = "local"
	if err := service.SaveUserConfig(saved); err != nil {
		t.Fatal(err)
	}
	display := service.GrokBuildMenu("chat")
	if display.Profile != "local" || display.OverrideID != "" || host.ConfigManager().GrokBuildMode() != "profile" {
		t.Fatal("运行中的本地菜单继承了原账号选择或未暂停配套服务")
	}
	if err := service.ChooseGrokBuildModel(ctx, account.Scope("chat"), local.GrokBuildChoice{ID: "second"}); err == nil {
		t.Fatal("保存了切换资料前的选择")
	}
	if err := service.ChooseGrokBuildModel(ctx, display.Scope(""), local.GrokBuildChoice{ID: "first"}); err != nil {
		t.Fatal(err)
	}
	assertStartupOriginalAuth(t, original)
	saved, err = service.LoadUserConfig()
	if err != nil || saved.Routing.GrokBuildLocalModelID != "first" || saved.Routing.GrokBuildModelID != "second" {
		t.Fatal("两套默认模型没有独立保存")
	}
	saved.Routing.GrokBuildProfile = "account"
	if err := service.SaveUserConfig(saved); err != nil {
		t.Fatal(err)
	}
	if service.GrokBuildMenu("chat").OverrideID != "first" || service.GrokBuildMenu("").DefaultID != "second" || host.ConfigManager().GrokBuildMode() != "connected" {
		t.Fatal("切换回来后没有恢复原账号配置")
	}
	assertStartupOriginalAuth(t, original)
	if err := service.currentProxy().Stop(ctx); err != nil {
		t.Fatal(err)
	}
	if service.GrokBuildMenu("chat").Enabled || service.ChooseGrokBuildModel(ctx, account.Scope("chat"), local.GrokBuildChoice{ID: "second"}) == nil {
		t.Fatal("停止本地服务后菜单仍开放")
	}
	service.ShutdownForQuit()
	assertStartupOriginalAuth(t, original)
}
