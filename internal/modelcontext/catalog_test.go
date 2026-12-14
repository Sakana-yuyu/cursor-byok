package modelcontext

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"
)

func TestCatalogLoadsSharedRulesInOrder(t *testing.T) {
	var doc modelsCatalogDoc
	if err := json.Unmarshal(modelsCatalogJSON, &doc); err != nil {
		t.Fatal(err)
	}
	if len(doc.Rules) != len(capabilityRules) {
		t.Fatalf("loaded %d rules, JSON has %d", len(capabilityRules), len(doc.Rules))
	}
	for i, raw := range doc.Rules {
		loaded := capabilityRules[i]
		if loaded.pattern.String() != raw.Pattern || loaded.capability.ContextWindowTokens != raw.ContextWindowTokens || loaded.capability.MaxOutputTokens != raw.MaxOutputTokens || loaded.capability.SupportsThinking != raw.SupportsThinking {
			t.Fatalf("rule %d differs from shared JSON: %+v", i, loaded.capability)
		}
	}
}

func TestSpecificCapabilityAndEstimateSources(t *testing.T) {
	for _, id := range []string{"gpt-6.1-sol", "models/GPT_6.1_SOL", "provider/gpt-6.1-sol-latest"} {
		cap := Capabilities(id)
		if cap == nil || cap.ContextWindowTokens != 1050000 || cap.MaxOutputTokens != 128000 || cap.Source != "builtin_catalog" {
			t.Fatalf("%s: %+v", id, cap)
		}
	}
	if got := Capabilities("gpt-6-future"); got == nil || got.Source != "family_estimate" {
		t.Fatalf("family fallback must be labeled: %+v", got)
	}
	if got := Capabilities("brand-new-unknown"); got != nil {
		t.Fatalf("unknown must not acquire a made-up ceiling: %+v", got)
	}
}

func TestNamespacesPreserveSpecificCapabilities(t *testing.T) {
	for _, tt := range []struct{ model, display string }{
		{"qwen3.8-max-preview", "Qwen3-8-Max-Preview"},
		{"m3.1-flash", "MiniMax-M3.1-Flash"},
		{"minimax-m2.7-highspeed", "MiniMax-M2.7-highspeed"},
		{"deepseek-v4.1-flash", "DeepSeek V4.1 Flash"},
		{"grok-4.7-fast", "Grok 4.7 Fast"},
		{"cursor-grok-4.5-low", "Grok 4.5"},
		{"gpt-6.1-sol", "GPT-6.1 Sol"},
		{"gpt-5.6-luna", "GPT-5.6 Luna"},
		{"claude-opus-5.5", "Claude Opus 5.5"},
		{"claude-sonnet-5.5", "Claude Sonnet 5.5"},
		{"gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"},
		{"glm-5.3-flash", "GLM-5.3-Flash"},
		{"doubao-seed-2.1-pro", "Doubao Seed 2.1 Pro"},
	} {
		base := Capabilities(tt.model)
		if base == nil || base.DisplayName != tt.display {
			t.Fatalf("specific model %s: %+v, want %s", tt.model, base, tt.display)
		}
		for _, namespace := range []string{"Qwen", "MiniMax", "DeepSeek", "Claude", "GPT-6", "GLM", "owner-a", "owner-b/subteam"} {
			for _, id := range []string{namespace + "/" + tt.model, "models/" + namespace + "/" + strings.ToUpper(strings.ReplaceAll(tt.model, "-", "_"))} {
				got := Capabilities(id)
				if !reflect.DeepEqual(got, base) {
					t.Errorf("namespace %s changed capability: %+v != %+v", id, got, base)
				}
				if WindowTokens(id) != base.ContextWindowTokens || MaxOutputTokens(id) != base.MaxOutputTokens {
					t.Errorf("legacy token lookup differs for %s", id)
				}
			}
		}
	}
	if got := Capabilities("Qwen/not-a-known-model"); got != nil {
		t.Fatalf("namespace alone must not create family capability: %+v", got)
	}
}

func TestWindowTokensFromSpreadsheetRules(t *testing.T) {
	tests := map[string]int{
		"claude-opus-4-8":          1_000_000,
		"claude-sonnet-4.6-latest": 1_000_000,
		"gpt-5.6-luna":             272_000, // Codex 实际上限（非理论 1M）
		"gpt-5.6-sol":              272_000,
		"gpt-5.6-terra":            272_000,
		"gpt-5.6":                  1_000_000, // 无后缀=理论最大值
		"gpt-5.5":                  400_000,
		"gpt-5.4":                  400_000,
		"gpt-4o":                   128_000,
		"grok-4.5":                 500_000,
		"grok-4.20-fast":           1_000_000,
		"Qwen/Qwen3.8-Max-Preview": 1_000_000,
		"deepseek-v4-pro":          1_048_576,
		"kimi-k2.6":                256_000,
		"glm-5.2":                  1_000_000,
		"glm-5.3":                  1_000_000,
		"glm-5.3-flash":            1_000_000,
		"glm-4-long":               1_000_000,
		"claude-fable-5-1":         1_000_000,
		"claude-opus-5":            1_000_000,
		"gpt-6-astra":              1_050_000,
		"gemini-3.8-flash":         1_048_576,
	}
	for modelID, want := range tests {
		if got := WindowTokens(modelID); got != want {
			t.Errorf("WindowTokens(%q) = %d, want %d", modelID, got, want)
		}
	}
}

func TestMaxOutputTokensKnownModels(t *testing.T) {
	// glm-5.3 系列必须命中专属规则（128K 输出），不得落 ^glm 兜底（4096）：
	// 兜底值会让思考 token 耗尽 max_tokens，复现「只思考不产出」的截断循环。
	tests := map[string]int{
		"glm-5.3":        128_000,
		"glm-5.3-flash":  128_000,
		"glm-5.3-flashx": 128_000,
		"glm-5.2":        128_000,
		"glm-4.6":        128_000,
		"glm-4.5-air":    98_304,
		"glm-4.6v":       32_000,
		"gpt-6-astra":    128_000,
	}
	for modelID, want := range tests {
		if got := MaxOutputTokens(modelID); got != want {
			t.Errorf("MaxOutputTokens(%q) = %d, want %d", modelID, got, want)
		}
	}
}

func TestResolveKeepsExplicitValue(t *testing.T) {
	if got := Resolve("gpt-4o", 42_000); got != 42_000 {
		t.Fatalf("Resolve() = %d, want 42000", got)
	}
	if got := Resolve("unknown-model", 0); got != 0 {
		t.Fatalf("Resolve() unknown = %d, want 0", got)
	}
}

func TestCapabilitiesKnownModels(t *testing.T) {
	tests := []struct {
		modelID        string
		wantVision     bool
		wantThinking   bool
		wantTools      bool
		wantContextMin int
	}{
		// Claude — 支持视觉和思考
		{"claude-sonnet-4.6", true, true, true, 1_000_000},
		{"claude-opus-4.8-latest", true, true, true, 1_000_000},
		// GPT-4o — 支持视觉，不支持思考
		{"gpt-4o", true, false, true, 128_000},
		// GPT-5 — 支持思考
		{"gpt-5", true, true, true, 1_000_000},
		// Gemini 2.5 — 支持视觉和音频（官方 2M 上下文）
		{"gemini-2.5-pro", true, true, true, 2_000_000},
		// 官网旧版 Flash 别名已转到支持图片的新版，Pro 仍为纯文本。
		{"deepseek-v4-flash", true, true, true, 1_048_576},
		{"deepseek-v4-pro", false, true, true, 1_048_576},
		// Kimi K2.6 — 不支持视觉
		{"kimi-k2.6", false, false, true, 256_000},
		// Kimi 3.0 / K3 — 多模态，支持视觉（回归：曾误判为纯文本导致图片被剥离）
		{"kimi-3.0", true, false, true, 256_000},
		{"kimi-k3", true, false, true, 256_000},
		// GLM-5.2 — 2026-09 官方文档：1M 窗口、纯文本
		{"glm-5.2", false, true, true, 1_000_000},
		// GLM-5.3 系列 — 1M 窗口 / 128K 输出 / 推理恒开；不得再落入 ^glm 兜底
		//（兜底 maxOutput=4096 会被思考 token 耗尽，产生零可见输出截断）。
		{"glm-5.3", false, true, true, 1_000_000},
		{"glm-5.3-flash", true, true, true, 1_000_000},
		// MiMo — 支持思考
		{"mimo", false, true, true, 128_000},
		{"mimo-vl", true, true, true, 128_000},
		// MiniMax
		{"minimax", false, false, true, 256_000},
		{"minimax-vl", true, false, true, 256_000},
		// StepFun
		{"step-2", true, true, true, 512_000},
		{"step-1v", true, false, true, 128_000},
	}

	for _, tt := range tests {
		c := Capabilities(tt.modelID)
		if c == nil {
			t.Errorf("Capabilities(%q) returned nil, want non-nil", tt.modelID)
			continue
		}
		if c.SupportsVision != tt.wantVision {
			t.Errorf("Capabilities(%q).SupportsVision = %v, want %v", tt.modelID, c.SupportsVision, tt.wantVision)
		}
		if c.SupportsThinking != tt.wantThinking {
			t.Errorf("Capabilities(%q).SupportsThinking = %v, want %v", tt.modelID, c.SupportsThinking, tt.wantThinking)
		}
		if c.SupportsTools != tt.wantTools {
			t.Errorf("Capabilities(%q).SupportsTools = %v, want %v", tt.modelID, c.SupportsTools, tt.wantTools)
		}
		if c.ContextWindowTokens < tt.wantContextMin {
			t.Errorf("Capabilities(%q).ContextWindowTokens = %d, want >= %d", tt.modelID, c.ContextWindowTokens, tt.wantContextMin)
		}
	}
}

func TestCapabilitiesUnknownModel(t *testing.T) {
	if got := Capabilities("unknown-model-xyz"); got != nil {
		t.Errorf("Capabilities(unknown) = %v, want nil", got)
	}
}

func TestLookup(t *testing.T) {
	covered := Lookup("claude-sonnet-4.6")
	if !covered.Covered {
		t.Fatalf("Lookup(claude-sonnet-4.6).Covered = false, want true")
	}
	if covered.NormalizedID != "claude-sonnet-4.6" {
		t.Errorf("Lookup().NormalizedID = %q, want %q", covered.NormalizedID, "claude-sonnet-4.6")
	}
	if covered.Capability == nil {
		t.Fatalf("Lookup(claude-sonnet-4.6).Capability = nil, want non-nil")
	}

	// 带前缀/大小写/下划线的模型名应标准化后命中
	withPrefix := Lookup("  Models/CLAUDE_SONNET-4.6 ")
	if !withPrefix.Covered {
		t.Errorf("Lookup(%q).Covered = false, want true", "  Models/CLAUDE_SONNET-4.6 ")
	}
	if withPrefix.NormalizedID != "claude-sonnet-4.6" {
		t.Errorf("Lookup().NormalizedID = %q, want %q", withPrefix.NormalizedID, "claude-sonnet-4.6")
	}

	uncovered := Lookup("brand-new-model-xyz")
	if uncovered.Covered {
		t.Errorf("Lookup(unknown).Covered = true, want false")
	}
	if uncovered.NormalizedID != "brand-new-model-xyz" {
		t.Errorf("Lookup(unknown).NormalizedID = %q, want %q", uncovered.NormalizedID, "brand-new-model-xyz")
	}
	if uncovered.Capability != nil {
		t.Errorf("Lookup(unknown).Capability = %v, want nil", uncovered.Capability)
	}

	// 空/空白输入：不覆盖且无标准化 ID
	empty := Lookup("   ")
	if empty.Covered || empty.NormalizedID != "" || empty.Capability != nil {
		t.Errorf("Lookup(blank) = %+v, want empty result", empty)
	}
}

func TestNormalizeModelID(t *testing.T) {
	cases := map[string]string{
		"  CLAUDE_SONNET-4.6 ":    "claude-sonnet-4.6",
		"models/gpt-4o":           "gpt-4o",
		"provider/gemini-2.5-pro": "gemini-2.5-pro",
		"kimi-k3":                 "kimi-k3",
		"":                        "",
	}
	for input, want := range cases {
		if got := NormalizeModelID(input); got != want {
			t.Errorf("NormalizeModelID(%q) = %q, want %q", input, got, want)
		}
	}
}

func TestSupportsVisionKnownModels(t *testing.T) {
	mustTrue := []string{"deepseek-v4-flash", "claude-sonnet-4.6", "gpt-4o", "gemini-2.5-pro", "grok-4.5"}
	for _, id := range mustTrue {
		got := SupportsVision(id)
		if got == nil || !*got {
			t.Errorf("SupportsVision(%q) = %v, want true", id, got)
		}
	}

	mustFalse := []string{"kimi-k2.6", "deepseek-v4-pro", "moonshot-v1"}
	for _, id := range mustFalse {
		got := SupportsVision(id)
		if got == nil || *got {
			t.Errorf("SupportsVision(%q) = %v, want false", id, got)
		}
	}

	// 未知模型返回 nil（保守策略）
	if got := SupportsVision("totally-unknown-model"); got != nil {
		t.Errorf("SupportsVision(unknown) = %v, want nil", got)
	}
}

func TestBuiltinPricingKimiCurrentPricing(t *testing.T) {
	tests := []struct {
		modelID    string
		wantInput  float64
		wantOutput float64
		wantCache  float64
	}{
		// 2026-08 官方现价（platform.kimi.ai）：K3 = $3/$15/$0.30，
		// K2.6 = $0.95/$4/$0.16，K2.7(code) = $0.95/$4/$0.19。
		{"kimi-k3", 3.0, 15.0, 0.3},
		{"kimi-3.0", 3.0, 15.0, 0.3},
		{"kimi-k2.6", 0.95, 4.0, 0.16},
		{"kimi-k2.7", 0.95, 4.0, 0.19},
	}
	for _, tt := range tests {
		c := Capabilities(tt.modelID)
		if c == nil || c.Pricing == nil {
			t.Errorf("Capabilities(%q) pricing = nil, want builtin pricing", tt.modelID)
			continue
		}
		if c.Pricing.Input == nil || *c.Pricing.Input != tt.wantInput {
			t.Errorf("Capabilities(%q) input = %#v, want %v", tt.modelID, c.Pricing.Input, tt.wantInput)
		}
		if c.Pricing.Output == nil || *c.Pricing.Output != tt.wantOutput {
			t.Errorf("Capabilities(%q) output = %#v, want %v", tt.modelID, c.Pricing.Output, tt.wantOutput)
		}
		if c.Pricing.CacheRead == nil || *c.Pricing.CacheRead != tt.wantCache {
			t.Errorf("Capabilities(%q) cacheRead = %#v, want %v", tt.modelID, c.Pricing.CacheRead, tt.wantCache)
		}
		if c.Pricing.Currency != "USD" {
			t.Errorf("Capabilities(%q) currency = %q, want USD", tt.modelID, c.Pricing.Currency)
		}
	}
}

func TestReasoningEffortsKnownModels(t *testing.T) {
	// 2026-09 官方文档：GLM-5.3/5.3-Flash 仅接受 low/high/max（且不可禁用思考）；
	// GLM-5.2 接受全部档位（none/minimal 表示放弃思考，low/medium 内部映射 high）；
	// Claude 自适应思考为 low~max 五档（默认 high）；GPT-6 Astra 无 none 档；
	// Gemini 3.8/3.7 Flash 为 low/medium/high（minimal 报错）。
	tests := []struct {
		modelID string
		want    []string
	}{
		{"glm-5.3", []string{"low", "high", "max"}},
		{"glm-5.3-flash", []string{"low", "high", "max"}},
		{"glm-5.2", []string{"none", "minimal", "low", "medium", "high", "xhigh", "max"}},
		{"claude-fable-5-1", []string{"low", "medium", "high", "xhigh", "max"}},
		{"claude-opus-5", []string{"low", "medium", "high", "xhigh", "max"}},
		{"gpt-6-astra", []string{"low", "medium", "high", "xhigh", "max"}},
		{"gemini-3.8-flash", []string{"low", "medium", "high"}},
	}
	for _, tt := range tests {
		c := Capabilities(tt.modelID)
		if c == nil {
			t.Errorf("Capabilities(%q) returned nil, want non-nil", tt.modelID)
			continue
		}
		if len(c.ReasoningEfforts) != len(tt.want) {
			t.Errorf("Capabilities(%q).ReasoningEfforts = %v, want %v", tt.modelID, c.ReasoningEfforts, tt.want)
			continue
		}
		for i := range tt.want {
			if c.ReasoningEfforts[i] != tt.want[i] {
				t.Errorf("Capabilities(%q).ReasoningEfforts = %v, want %v", tt.modelID, c.ReasoningEfforts, tt.want)
				break
			}
		}
	}
	// 不支持强度选择的模型应为 nil（仅开关思考或档位未知）
	for _, modelID := range []string{"glm-5.1", "glm-4.6", "claude-haiku-4-5", "gemini-3.6-flash"} {
		if c := Capabilities(modelID); c != nil && c.ReasoningEfforts != nil {
			t.Errorf("Capabilities(%q).ReasoningEfforts = %v, want nil", modelID, c.ReasoningEfforts)
		}
	}
}

func TestBuiltinPricingNewModels(t *testing.T) {
	// 2026-09 官方现价（USD/百万 token）：Anthropic、OpenAI、Google、智谱 z.ai 国际价。
	tests := []struct {
		modelID    string
		wantInput  float64
		wantOutput float64
		wantCache  float64
	}{
		{"claude-fable-5-1", 10, 50, 0.25},
		{"claude-opus-5", 5, 25, 0.5},
		{"claude-sonnet-5", 2, 10, 0.2},
		{"gpt-6-astra", 10, 50, 1},
		{"gpt-5.6-sol", 4, 20, 0.4},
		{"gpt-5.6-terra", 2, 12, 0.2},
		{"gpt-5.6-luna", 0.2, 1.2, 0.02},
		{"gemini-3.8-flash", 1.5, 7.5, 0.15},
		{"glm-5.3", 1.4, 4.4, 0.26},
		{"glm-5.3-flash", 0.15, 0.5, 0.03},
	}
	for _, tt := range tests {
		c := Capabilities(tt.modelID)
		if c == nil || c.Pricing == nil {
			t.Errorf("Capabilities(%q) pricing = nil, want builtin pricing", tt.modelID)
			continue
		}
		if c.Pricing.Input == nil || *c.Pricing.Input != tt.wantInput {
			t.Errorf("Capabilities(%q) input = %#v, want %v", tt.modelID, c.Pricing.Input, tt.wantInput)
		}
		if c.Pricing.Output == nil || *c.Pricing.Output != tt.wantOutput {
			t.Errorf("Capabilities(%q) output = %#v, want %v", tt.modelID, c.Pricing.Output, tt.wantOutput)
		}
		if c.Pricing.CacheRead == nil || *c.Pricing.CacheRead != tt.wantCache {
			t.Errorf("Capabilities(%q) cacheRead = %#v, want %v", tt.modelID, c.Pricing.CacheRead, tt.wantCache)
		}
		if c.Pricing.Currency != "USD" {
			t.Errorf("Capabilities(%q) currency = %q, want USD", tt.modelID, c.Pricing.Currency)
		}
	}
}

func TestCapabilitiesOctober2026Models(t *testing.T) {
	// 2026-10 新增模型：中转站渠道常见命名（含 Cursor cursor-grok-4.5-* 前缀变体）
	// 必须命中专属规则，不得落入 ^grok / ^gpt-?6 等兜底规则拿到错误窗口与价格。
	tests := []struct {
		modelID       string
		wantName      string
		wantContext   int
		wantVision    bool
		wantInput     float64 // pricing input；composer-2.5 无 cacheRead 用 -1 标记
		wantOutput    float64
		wantCacheRead float64
		wantEfforts   []string
		noCacheRead   bool
	}{
		{"grok-4.6", "Grok 4.6", 500_000, true, 2, 6, 0.5, []string{"low", "medium", "high", "xhigh"}, false},
		{"grok-4.7", "Grok 4.7", 500_000, true, 2, 6, 0.5, []string{"low", "medium", "high", "xhigh"}, false},
		{"grok-4.7-fast", "Grok 4.7 Fast", 500_000, true, 4, 12, 1, []string{"low", "medium", "high", "xhigh"}, false},
		{"cursor-grok-4.5-high", "Grok 4.5", 500_000, true, 2, 6, 0.3, []string{"low", "medium", "high"}, false},
		{"cursor-grok-4.5-low-fast", "Grok 4.5", 500_000, true, 2, 6, 0.3, []string{"low", "medium", "high"}, false},
		{"grok-4.3", "Grok 4.3", 1_000_000, true, 1.25, 2.5, 0.2, []string{"none", "low", "medium"}, false},
		{"grok-4.20-0309-reasoning", "Grok 4.20", 1_000_000, true, 1.25, 2.5, 0.2, nil, false},
		{"grok-4.20-multi-agent-0309", "Grok 4.20 Multi-Agent", 1_000_000, true, 1.25, 2.5, 0.2, []string{"low", "medium", "high", "xhigh"}, false},
		{"claude-opus-5.5", "Claude Opus 5.5", 1_000_000, true, 4, 20, 0.4, []string{"low", "medium", "high", "xhigh", "max"}, false},
		{"claude-opus-5-5-thinking", "Claude Opus 5.5", 1_000_000, true, 4, 20, 0.4, []string{"low", "medium", "high", "xhigh", "max"}, false},
		{"claude-sonnet-5.5", "Claude Sonnet 5.5", 1_000_000, true, 2, 10, 0.1, []string{"low", "medium", "high", "xhigh", "max"}, false},
		{"claude-sonnet-5-5", "Claude Sonnet 5.5", 1_000_000, true, 2, 10, 0.1, []string{"low", "medium", "high", "xhigh", "max"}, false},
		{"gpt-6-luna", "GPT-6 Luna", 1_050_000, true, 0.1, 0.5, 0.01, []string{"none", "low", "medium", "high", "xhigh", "max"}, false},
		{"composer-2.5", "Composer 2.5", 200_000, false, 0.5, 2.5, 0, nil, true},
		// MiniMax-M3.1-Flash：思考为 enabled/adaptive 开关式（无枚举档位，efforts=nil）
		{"minimax-m3.1-flash", "MiniMax-M3.1-Flash", 1_000_000, true, 0.15, 0.6, 0.015, nil, false},
		{"minimax-m3.1", "MiniMax-M3.1-Flash", 1_000_000, true, 0.15, 0.6, 0.015, nil, false},
		{"MiniMax/M3.1-Flash", "MiniMax-M3.1-Flash", 1_000_000, true, 0.15, 0.6, 0.015, nil, false},
		{"m3.1-flash", "MiniMax-M3.1-Flash", 1_000_000, true, 0.15, 0.6, 0.015, nil, false},
		// 2026-10 第二批：国内外新模型
		{"claude-haiku-5.5", "Claude Haiku 5.5", 1_000_000, true, 0.1, 0.5, 0.01, nil, false},
		{"gpt-6.1-sol", "GPT-6.1 Sol", 1_050_000, true, 2, 10, 0.1, []string{"low", "medium", "high", "xhigh", "max"}, false},
		{"deepseek-v4.1-flash", "DeepSeek V4.1 Flash", 1_048_576, true, 0.3, 1.2, 0.006, []string{"none", "low", "high", "max"}, false},
		{"qwen3.8-flash", "Qwen3.8-Flash", 1_000_000, true, 0.15, 0.47, 0.015, nil, false},
		{"doubao-seed-2-1-pro", "Doubao Seed 2.1 Pro", 1_000_000, true, 6, 30, 1.2, nil, false},
		{"doubao-seed-2.1-pro-0915", "Doubao Seed 2.1 Pro", 1_000_000, true, 6, 30, 1.2, nil, false},
	}
	for _, tt := range tests {
		c := Capabilities(tt.modelID)
		if c == nil {
			t.Errorf("Capabilities(%q) returned nil, want non-nil", tt.modelID)
			continue
		}
		if c.DisplayName != tt.wantName {
			t.Errorf("Capabilities(%q).DisplayName = %q, want %q", tt.modelID, c.DisplayName, tt.wantName)
		}
		if c.ContextWindowTokens != tt.wantContext {
			t.Errorf("Capabilities(%q).ContextWindowTokens = %d, want %d", tt.modelID, c.ContextWindowTokens, tt.wantContext)
		}
		if c.SupportsVision != tt.wantVision {
			t.Errorf("Capabilities(%q).SupportsVision = %v, want %v", tt.modelID, c.SupportsVision, tt.wantVision)
		}
		if c.Pricing == nil || c.Pricing.Input == nil || *c.Pricing.Input != tt.wantInput {
			t.Errorf("Capabilities(%q) input = %#v, want %v", tt.modelID, c.Pricing, tt.wantInput)
			continue
		}
		if c.Pricing.Output == nil || *c.Pricing.Output != tt.wantOutput {
			t.Errorf("Capabilities(%q) output = %#v, want %v", tt.modelID, c.Pricing.Output, tt.wantOutput)
		}
		if tt.noCacheRead {
			if c.Pricing.CacheRead != nil {
				t.Errorf("Capabilities(%q) cacheRead = %#v, want nil", tt.modelID, c.Pricing.CacheRead)
			}
		} else if c.Pricing.CacheRead == nil || *c.Pricing.CacheRead != tt.wantCacheRead {
			t.Errorf("Capabilities(%q) cacheRead = %#v, want %v", tt.modelID, c.Pricing.CacheRead, tt.wantCacheRead)
		}
		if len(c.ReasoningEfforts) != len(tt.wantEfforts) {
			t.Errorf("Capabilities(%q).ReasoningEfforts = %v, want %v", tt.modelID, c.ReasoningEfforts, tt.wantEfforts)
			continue
		}
		for i := range tt.wantEfforts {
			if c.ReasoningEfforts[i] != tt.wantEfforts[i] {
				t.Errorf("Capabilities(%q).ReasoningEfforts = %v, want %v", tt.modelID, c.ReasoningEfforts, tt.wantEfforts)
				break
			}
		}
	}
}
