// Package grokpicker 为助手启动的 Grok Build 本地对话提供模型按钮。
package grokpicker

import (
	"context"
	"slices"
	"strings"
	"unicode"

	"cursor/internal/i18n"
	local "cursor/internal/runtime"
)

type Source interface {
	GrokBuildMenu(chat string) local.GrokBuildMenu
	ChooseGrokBuildModel(ctx context.Context, scope local.GrokBuildScope, choice local.GrokBuildChoice) error
}

func tr(key string) string { return i18n.T(i18n.CurrentLocale(), "picker."+key) }

func singleLine(text string, limit int) string {
	text = strings.Join(strings.FieldsFunc(text, func(r rune) bool {
		return unicode.IsControl(r) || unicode.IsSpace(r) || unicode.In(r, unicode.Bidi_Control)
	}), " ")
	r := []rune(text)
	if len(r) > limit {
		return string(r[:limit-1]) + "…"
	}
	return text
}

func modelLabel(m local.GrokBuildModel) string {
	if name := singleLine(m.Name, 96); name != "" {
		return name
	}
	return singleLine(m.Model, 96)
}

func automatic(menu local.GrokBuildMenu, chat bool) bool {
	return menu.OverrideID == "" && (chat || menu.DefaultID == "")
}

func buttonText(menu local.GrokBuildMenu, chat bool) string {
	model, ok := menu.Find(menu.CurrentID())
	if !ok {
		return tr("invalid")
	}
	if automatic(menu, chat) {
		return "Auto"
	}
	return modelLabel(model)
}

// 菜单显示期间可能发生配置热更新或切换会话，禁止按过期的数组下标提交。
func canChoose(open anchor, before local.GrokBuildMenu, now anchor, after local.GrokBuildMenu, id string) bool {
	if !before.Enabled || !after.Enabled || open != now || before.Profile != after.Profile || before.OverrideID != after.OverrideID || before.DefaultID != after.DefaultID || before.DefaultEffort != after.DefaultEffort || before.OverrideEffort != after.OverrideEffort {
		return false
	}
	if id == "" {
		if open.chat == "" {
			return before.OverrideID == ""
		}
		return before.OverrideID != ""
	}
	a, ok := before.Find(id)
	b, enabled := after.Find(id)
	return ok && enabled && a.ID == b.ID && a.Name == b.Name && a.Model == b.Model && a.GroupName == b.GroupName && a.Effort == b.Effort && slices.Equal(a.Efforts, b.Efforts)
}
