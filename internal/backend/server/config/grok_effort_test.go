package config

import (
	"os"
	"path/filepath"
	"testing"

	local "cursor/internal/runtime"
)

func TestGrokBuildPickerEffort(t *testing.T) {
	store := NewStore(filepath.Join(t.TempDir(), "settings.yaml"), "")
	cfg := DefaultConfig()
	cfg.Routing.GrokBuildProfile = "local"
	cfg.Routing.GrokBuildChatPicker = true
	cfg.Routing.GrokBuildModelID = "a"
	for _, id := range []string{"a", "b"} {
		cfg.ModelAdapters = append(cfg.ModelAdapters, ModelAdapterConfig{
			ID: id, ModelID: id, DisplayName: id, Type: "openai", BaseURL: "http://127.0.0.1:1", APIKey: "test", TooltipData: id,
			ReasoningEffort: "medium", CustomThinkingEfforts: []string{"turbo"},
		})
	}
	if _, err := store.Save(t.Context(), cfg); err != nil {
		t.Fatal(err)
	}
	m, err := NewManager(t.Context(), store)
	if err != nil {
		t.Fatal(err)
	}
	menu := m.GrokBuildMenu("chat")
	choice := local.GrokBuildChoice{ID: "a", Effort: "turbo"}
	if _, err = m.SetGrokBuildDefaultChoice(t.Context(), "local", choice); err != nil {
		t.Fatal(err)
	}
	scope := menu.Scope("chat")
	if err = m.SetGrokBuildChatChoice(scope, local.GrokBuildChoice{ID: "b", Effort: "low"}); err != nil {
		t.Fatal(err)
	}
	for _, invalid := range []local.GrokBuildChoice{{ID: "b", Effort: "high"}, {ID: "b", Effort: "unknown"}, {ID: "", Effort: "low"}, {ID: "missing"}} {
		if m.SetGrokBuildChatChoice(scope, invalid) == nil {
			t.Fatal("接受了无效会话档位")
		}
		if _, err = m.SetGrokBuildDefaultChoice(t.Context(), "local", invalid); err == nil {
			t.Fatal("接受了无效默认档位")
		}
	}
	if got := m.GrokBuildMenu("chat").CurrentChoice(); got.ID != "b" || got.Effort != "low" {
		t.Fatalf("会话选择被覆盖 %v", got)
	}
	if got := m.GrokBuildMenu("other").CurrentChoice(); got != choice {
		t.Fatalf("默认选择错误 %v", got)
	}
	if err = m.SetGrokBuildChatModel(scope, ""); err != nil || m.GrokBuildMenu("chat").CurrentChoice() != choice {
		t.Fatal("Auto 未恢复默认模型与档位")
	}
	reloaded, err := NewManager(t.Context(), store)
	if err != nil {
		t.Fatal(err)
	}
	if reloaded.GrokBuildMenu("chat").CurrentChoice() != choice {
		t.Fatal("默认值没有持久化")
	}
	account := m.Current()
	account.Routing.GrokBuildProfile = "account"
	if _, err = m.Save(t.Context(), account); err != nil {
		t.Fatal(err)
	}
	if got := m.GrokBuildMenu("chat").CurrentChoice(); got.ID != "a" || got.Effort != "" {
		t.Fatalf("本地资料覆盖了原账号档位 %v", got)
	}
	if _, err = m.SetGrokBuildDefaultChoice(t.Context(), "local", choice); err == nil {
		t.Fatal("旧菜单仍能修改另一份资料")
	}
	if _, err = m.SetGrokBuildDefaultChoice(t.Context(), "account", local.GrokBuildChoice{}); err != nil {
		t.Fatal(err)
	}
	if got := m.GrokBuildMenu("chat"); got.DefaultID != "" || got.CurrentID() != "a" || got.DefaultEffort != "" {
		t.Fatal("未恢复首个可用模型")
	}
}

func TestGrokBuildPickerFirstRun(t *testing.T) {
	home := t.TempDir()
	t.Setenv("USERPROFILE", home)
	t.Setenv("HOME", home)
	if err := os.MkdirAll(filepath.Join(home, ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		yaml string
		want bool
	}{
		{"", true}, {"routing:\n    mode: local\n", true}, {"routing:\n    mode: local\n    grokBuildChatPicker: false\n", false},
		{"routing:\n    mode: local\n    grokBuildMode: native\n", false},
		{"routing:\n    mode: local\n    grokBuildProfile: account\n", false},
		{"routing:\n    mode: local\n    grokBuildModelID: saved\n", false},
	} {
		path := filepath.Join(t.TempDir(), "config.yaml")
		if tc.yaml != "" {
			if err := os.WriteFile(path, []byte(tc.yaml), 0600); err != nil {
				t.Fatal(err)
			}
		}
		store := NewStore(path, "")
		for range 2 {
			cfg, err := store.Load(t.Context())
			if err != nil || cfg.Routing.GrokBuildChatPicker != tc.want || cfg.Routing.GrokBuildMode != "native" || cfg.Routing.GrokBuildProfile != "account" {
				t.Fatalf("首次进入、旧设置或重复读取异常 %q %v %v", tc.yaml, cfg.Routing.GrokBuildChatPicker, err)
			}
		}
	}
}

func TestGrokBuildPickerLimits(t *testing.T) {
	for _, tc := range []struct {
		channel, policy, display string
		high, custom             bool
	}{
		{"medium", "", "medium", false, true}, {"max", "medium", "medium", false, true},
		{"xhigh", "high", "high", true, true}, {"high", "extra-high", "high", true, true},
		{"turbo", "", "turbo", true, true}, {"low", "high", "low", false, true},
	} {
		cfg := DefaultConfig()
		cfg.Routing.GrokBuildChatPicker = true
		cfg.Routing.Policy.Enabled = tc.policy != ""
		cfg.Routing.Policy.MaximumThinkingEffort = tc.policy
		cfg.ModelAdapters = []ModelAdapterConfig{{ID: "x", Source: local.ModelSourceThirdParty, Type: "openai", ReasoningEffort: tc.channel, CustomThinkingEfforts: []string{"turbo"}}}
		menu := grokMenu(cfg)
		if menu.Models[0].Effort != tc.display || menu.Accepts(local.GrokBuildChoice{ID: "x", Effort: "high"}) != tc.high || menu.Accepts(local.GrokBuildChoice{ID: "x", Effort: "turbo"}) != tc.custom {
			t.Errorf("错误的上限 %v %v", tc, menu.Models[0])
		}
	}
}
