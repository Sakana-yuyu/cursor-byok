package grokpicker

import (
	"strings"
	"testing"

	"cursor/internal/i18n"
	local "cursor/internal/runtime"
)

func menuFixture() local.GrokBuildMenu {
	return local.GrokBuildMenu{Enabled: true, Profile: "account", DefaultID: "a", Models: []local.GrokBuildModel{
		{ID: "a", Model: "gpt-6.1-sol", Name: "GPT & 6.1", GroupName: "A"},
		{ID: "b", Model: "deepseek-v4.1-flash-1017", GroupName: "B"},
	}}
}

func TestGrokBuildButtonAndMenu(t *testing.T) {
	m := menuFixture()
	chat := anchor{chat: testChat}
	if got := buttonText(m, false); got != "GPT & 6.1" {
		t.Fatalf("按钮标题 %q", got)
	}
	if label := panelSnapshot(m, true).Models[0]; label.Name != "GPT & 6.1" || !strings.Contains(label.Detail, "A") || !strings.Contains(label.Detail, "gpt-6.1-sol") {
		t.Fatal(label)
	}
	m.OverrideID = "b"
	if buttonText(m, false) != "deepseek-v4.1-flash-1017" {
		t.Fatal("未显示实际渠道")
	}
	if !canChoose(chat, m, chat, m, "") || !canChoose(chat, m, chat, m, "a") {
		t.Error("已有会话应能选择并恢复默认")
	}
	if canChoose(anchor{}, m, anchor{}, m, "") || canChoose(chat, m, anchor{}, m, "a") {
		t.Error("失去会话标识时应取消选择")
	}
	changed := menuFixture()
	changed.OverrideID = "b"
	changed.Models[0].Model = "different"
	if canChoose(chat, m, chat, changed, "a") {
		t.Error("菜单打开后渠道已被替换")
	}
	m.OverrideID = "missing"
	if buttonText(m, false) == "" || buttonText(m, false) == "GPT & 6.1" || canChoose(chat, m, chat, m, "missing") {
		t.Error("失效渠道不应显示为默认模型")
	}
	m.Enabled = false
	if canChoose(chat, m, chat, m, "a") {
		t.Error("直连模式不能选择本地渠道")
	}
	for _, lang := range []string{"zh-CN", "en-US", "ru-RU", "ja-JP"} {
		for _, key := range []string{"picker.local", "picker.chat", "picker.default", "picker.reset", "picker.invalid", "picker.failed", "picker.native"} {
			if s := i18n.T(lang, key); s == "" || s == key || lang != "zh-CN" && s == i18n.T("zh-CN", key) {
				t.Errorf("缺少 %s 的 %s", lang, key)
			}
		}
	}
}

func TestGrokBuildLabelIsSingleLine(t *testing.T) {
	m := menuFixture()
	m.Models[0].Name = "  A\tB\r\nC\x00D "
	if name := buttonText(m, false); name != "A B C D" {
		t.Fatal(name)
	}
	m.Models[0].Name = strings.Repeat("标", 5000)
	if len([]rune(panelSnapshot(m, true).Models[0].Name)) > 96 {
		t.Fatal("菜单项超长")
	}
}
