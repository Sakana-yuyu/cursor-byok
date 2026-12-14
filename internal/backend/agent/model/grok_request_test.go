package modeladapter

import "testing"

func TestGrokChatCompletionsParams(t *testing.T) {
	tests := []struct {
		model, effort string
		want          any
	}{
		{"grok-4.7", "low", "low"},
		{"grok-4.7", "max", "xhigh"},
		{"grok-4.5", "xhigh", "high"},
		{"grok-4.3", "high", "medium"},
		{"grok-4.3", "none", "none"},
		{"grok-4.6", "none", "low"},
		{"x-ai/grok-4.6", "medium", "medium"},
		{"grok-4", "high", nil},
		{"grok-code-fast-1", "high", nil},
		{"cursor-grok-4.5-high", "high", nil},
	}
	for _, tt := range tests {
		body := map[string]any{"reasoning_effort": tt.effort, "presence_penalty": 1, "frequency_penalty": 1, "stop": []string{"x"}}
		applyOpenAIChatCompletionsCompatibility(body, "https://api.x.ai/v1", tt.model, false)
		if body["reasoning_effort"] != tt.want {
			t.Errorf("%s %s: reasoning_effort = %v, want %v", tt.model, tt.effort, body["reasoning_effort"], tt.want)
		}
		if tt.model == "grok-code-fast-1" {
			continue
		}
		for _, key := range []string{"presence_penalty", "frequency_penalty", "stop"} {
			if _, ok := body[key]; ok {
				t.Errorf("%s: %s should be removed", tt.model, key)
			}
		}
	}
}

func TestGrokResponsesEffort(t *testing.T) {
	for _, tt := range []struct {
		model, effort, want string
	}{
		{"grok-4.7", "max", "xhigh"},
		{"grok-4.5", "xhigh", "high"},
		{"grok-4", "high", ""},
		{"grok-future", "max", "max"},
	} {
		body := map[string]any{"reasoning": map[string]any{"effort": tt.effort}}
		applyOpenAIResponsesCompatibility(body, "https://api.x.ai/v1", tt.model, false)
		reasoning, _ := body["reasoning"].(map[string]any)
		got, _ := reasoning["effort"].(string)
		if got != tt.want {
			t.Errorf("%s %s: effort = %q, want %q", tt.model, tt.effort, got, tt.want)
		}
	}
}

func TestGrokDisableThinking(t *testing.T) {
	if !openAIModelSupportsReasoningNone("grok-4.3") || openAIModelSupportsReasoningNone("grok-4.7") {
		t.Fatal("only grok-4.3 accepts reasoning effort none")
	}
}
