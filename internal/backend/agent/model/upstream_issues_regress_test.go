// upstream_issues_regress_test.go 上游 leookun/cursor-byok open issues 对应
// 缺口的回归保护：#310 deepseek reasoner 档位守卫、#290 无签名 thinking 回放
// 丢弃、#318 图片 content part 携带 detail 字段。
package modeladapter

import (
	"encoding/json"
	"testing"
)

func TestDeepSeekReasonerDropsReasoningEffort(t *testing.T) {
	buildBody := func() map[string]any {
		return map[string]any{
			"reasoning_effort": "medium",
			"max_tokens":       100,
		}
	}
	// deepseek-reasoner / deepseek-r1：档位删除，保留开关式 thinking
	for _, model := range []string{"deepseek-reasoner", "deepseek-r1-0528", "DeepSeek-R1"} {
		body := buildBody()
		applyOpenAIChatCompletionsCompatibility(body, "https://api.deepseek.com", model, false)
		if _, exists := body["reasoning_effort"]; exists {
			t.Fatalf("model %s: reasoning_effort should be dropped", model)
		}
		thinking, ok := body["thinking"].(map[string]any)
		if !ok || thinking["type"] != "enabled" {
			t.Fatalf("model %s: thinking enabled missing: %#v", model, body["thinking"])
		}
	}
	// deepseek-chat / v3 系：档位透传行为不变
	for _, model := range []string{"deepseek-chat", "deepseek-v3.2"} {
		body := buildBody()
		applyOpenAIChatCompletionsCompatibility(body, "https://api.deepseek.com", model, false)
		if body["reasoning_effort"] != "medium" {
			t.Fatalf("model %s: reasoning_effort = %#v, want preserved", model, body["reasoning_effort"])
		}
	}
}

func TestAnthropicUnsignedThinkingBlockDropped(t *testing.T) {
	unsigned := Message{Role: "assistant", ReasoningContent: "thinking body", ReasoningSignature: ""}
	blocks, err := anthropicProviderContentBlocks(unsigned, true)
	if err != nil {
		t.Fatalf("anthropicProviderContentBlocks(unsigned) failed: %v", err)
	}
	for _, block := range blocks {
		if block["type"] == "thinking" {
			t.Fatalf("unsigned thinking block was replayed: %#v", block)
		}
	}

	signed := Message{Role: "assistant", ReasoningContent: "thinking body", ReasoningSignature: "sig-1", ReasoningSignatureSource: ReasoningSignatureSourceAnthropic}
	blocks, err = anthropicProviderContentBlocks(signed, true)
	if err != nil {
		t.Fatalf("anthropicProviderContentBlocks(signed) failed: %v", err)
	}
	if len(blocks) == 0 || blocks[0]["type"] != "thinking" {
		t.Fatalf("signed thinking block missing: %#v", blocks)
	}
	if blocks[0]["signature"] != "sig-1" {
		t.Fatalf("signature missing on thinking block: %#v", blocks[0])
	}

	// 跨渠道签名（openai 来源）视同无效，同样丢弃
	foreign := Message{Role: "assistant", ReasoningContent: "thinking body", ReasoningSignature: "sig-2", ReasoningSignatureSource: "openai"}
	blocks, err = anthropicProviderContentBlocks(foreign, true)
	if err != nil {
		t.Fatalf("anthropicProviderContentBlocks(foreign) failed: %v", err)
	}
	for _, block := range blocks {
		if block["type"] == "thinking" {
			t.Fatalf("foreign-source thinking block was replayed: %#v", block)
		}
	}
}

func TestOpenAIImagePartsIncludeDetail(t *testing.T) {
	message := Message{Role: "user", ContentParts: []ContentPart{{
		Type:  contentPartTypeImage,
		Image: &ImageContent{Data: []byte("hello"), MIMEType: "image/png"},
	}}}

	// Chat completions 路径
	chatValue, err := openAIContentValue(message)
	if err != nil {
		t.Fatalf("openAIContentValue failed: %v", err)
	}
	chatParts, ok := chatValue.([]map[string]any)
	if !ok || len(chatParts) == 0 {
		t.Fatalf("unexpected chat content value: %#v", chatValue)
	}
	imageURL := chatParts[0]["image_url"].(map[string]any)
	if imageURL["detail"] != "auto" {
		t.Fatalf("chat image_url detail = %#v, want auto (issue #318)", imageURL["detail"])
	}

	// Responses 路径
	responsesParts, err := openAIResponsesMessageContent(message, false)
	if err != nil {
		t.Fatalf("openAIResponsesMessageContent failed: %v", err)
	}
	if len(responsesParts) == 0 {
		t.Fatalf("responses content parts empty")
	}
	if responsesParts[0]["detail"] != "auto" {
		t.Fatalf("responses input_image detail = %#v, want auto (issue #318)", responsesParts[0]["detail"])
	}
	if _, err := json.Marshal(responsesParts); err != nil {
		t.Fatalf("responses parts not marshalable: %v", err)
	}
}
