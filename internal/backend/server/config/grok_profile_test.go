package config

import (
	"path/filepath"
	"testing"
)

func TestGrokBuildProfileChoice(t *testing.T) {
	store := NewStore(filepath.Join(t.TempDir(), "settings.yaml"), "")
	cfg := DefaultConfig()
	for _, id := range []string{"one", "two"} {
		cfg.ModelAdapters = append(cfg.ModelAdapters, ModelAdapterConfig{
			ID: id, DisplayName: id, Type: "openai", ModelID: id, TooltipData: id, APIKey: "test", BaseURL: "http://127.0.0.1:1",
		})
	}
	cfg.Routing.GrokBuildMode = "connected"
	cfg.Routing.GrokBuildModelID = "one"
	cfg.Routing.GrokBuildChatPicker = true
	cfg.Routing.GrokBuildLocalModelID = "two"
	if _, err := store.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	m, err := NewManager(t.Context(), store)
	if err != nil {
		t.Fatal(err)
	}
	save := func(profile string) {
		t.Helper()
		c := m.Current()
		c.Routing.GrokBuildProfile = profile
		if _, err := m.Save(t.Context(), c); err != nil {
			t.Fatal(err)
		}
	}
	check := func(profile, mode, def, chat string) {
		t.Helper()
		menu := m.GrokBuildMenu("same")
		if !menu.Enabled || menu.Profile != profile || m.GrokBuildMode() != mode || m.GrokBuildModelID() != def || menu.DefaultID != def || menu.CurrentID() != chat {
			t.Fatalf("资料、模式或模型不匹配：%s / %s / %s / %s", menu.Profile, m.GrokBuildMode(), menu.DefaultID, menu.CurrentID())
		}
	}
	check("account", "connected", "one", "one")
	original := m.GrokBuildMenu("same").Scope("same")
	if err = m.SetGrokBuildChatModel(original, "two"); err != nil {
		t.Fatal(err)
	}
	save(" LOCAL ")
	check("local", "profile", "two", "two")
	if m.GrokBuildMenu("same").OverrideID != "" {
		t.Fatal("本地资料继承了原账号会话")
	}
	if m.SetGrokBuildChatModel(original, "one") == nil {
		t.Fatal("接受了原账号旧菜单的会话选择")
	}
	if _, err = m.SetGrokBuildDefaultModel(t.Context(), original.Profile, "one"); err == nil {
		t.Fatal("接受了原账号旧菜单的默认值")
	}
	local := m.GrokBuildMenu("same").Scope("same")
	if err = m.SetGrokBuildChatModel(local, "one"); err != nil {
		t.Fatal(err)
	}
	check("local", "profile", "two", "one")
	save("account")
	check("account", "connected", "one", "two")
	if m.SetGrokBuildChatModel(local, "") == nil {
		t.Fatal("资料切换后错误清空原账号选择")
	}
	if _, err = m.SetGrokBuildDefaultModel(t.Context(), original.Profile, "two"); err != nil {
		t.Fatal(err)
	}
	save("local")
	check("local", "profile", "two", "one")
	if _, err = m.SetGrokBuildDefaultModel(t.Context(), local.Profile, "one"); err != nil {
		t.Fatal(err)
	}
	m, err = NewManager(t.Context(), store)
	if err != nil {
		t.Fatal(err)
	}
	check("local", "profile", "one", "one")
	save("invalid")
	check("account", "connected", "two", "two")
	c := m.Current()
	c.Routing.GrokBuildProfile = "local"
	c.Routing.Mode = "upstream"
	if _, err = m.Save(t.Context(), c); err != nil {
		t.Fatal(err)
	}
	if m.GrokBuildMenu("same").Enabled || m.GrokBuildMode() == "profile" || m.GrokBuildModelID() != "" {
		t.Fatal("官方上游直连不能注入本地资料")
	}
}
