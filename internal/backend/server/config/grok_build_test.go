package config

import (
	"path/filepath"
	"testing"
)

func TestGrokBuildRoutingSetting(t *testing.T) {
	store := NewStore(filepath.Join(t.TempDir(), "config.yaml"), "")
	cfg := DefaultConfig()
	if cfg.Routing.GrokBuildMode != "native" {
		t.Fatal("新配置不应默认开启官方配套服务")
	}
	for _, tc := range []struct{ value, want string }{{"connected", "connected"}, {"compat", "compat"}, {"native", "native"}, {"", "native"}, {"typo", "native"}} {
		cfg.Routing.GrokBuildMode = tc.value
		if _, err := store.Save(t.Context(), cfg); err != nil {
			t.Fatal(err)
		}
		manager, err := NewManager(t.Context(), store)
		if err != nil {
			t.Fatal(err)
		}
		if manager.GrokBuildMode() != tc.want || manager.RoutingMode(t.Context()) != "local" {
			t.Fatalf("配置未恢复 %q %q", tc.value, manager.GrokBuildMode())
		}
	}
}

func TestGrokBuildChatPickerSetting(t *testing.T) {
	store := NewStore(filepath.Join(t.TempDir(), "config.yaml"), "")
	cfg := DefaultConfig()
	if cfg.Routing.GrokBuildChatPicker {
		t.Fatal("原有配置默认沿用助手选模")
	}
	cfg.Routing.GrokBuildModelID = "saved"
	for _, enabled := range []bool{true, false} {
		cfg.Routing.GrokBuildChatPicker = enabled
		if _, err := store.Save(t.Context(), cfg); err != nil {
			t.Fatal(err)
		}
		manager, err := NewManager(t.Context(), store)
		if err != nil {
			t.Fatal(err)
		}
		if manager.GrokBuildMenu("").Enabled != enabled || manager.GrokBuildModelID() != "saved" {
			t.Fatal("重读配置后选模方式或默认模型丢失")
		}
	}
}
