//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"context"
	"errors"
	"image"
	"testing"

	local "cursor/internal/runtime"
)

type testSource struct {
	menu         local.GrokBuildMenu
	chat, chosen string
	fail         bool
}

func (s *testSource) GrokBuildMenu(chat string) local.GrokBuildMenu { return s.menu }
func (s *testSource) ChooseGrokBuildModel(ctx context.Context, scope local.GrokBuildScope, selection local.GrokBuildChoice) error {
	if s.fail {
		return errors.New("保存失败")
	}
	s.chat, s.chosen = scope.Chat, selection.ID
	return nil
}

func TestGrokBuildAcceptSelection(t *testing.T) {
	old := view{host: 101, anchor: anchor{chat: testChat, box: image.Rect(300, 600, 478, 628)}, menu: menuFixture()}
	source := &testSource{menu: old.menu}
	action := choice{from: old, target: local.GrokBuildChoice{ID: "b"}}
	if !action.apply(t.Context(), old, source) || source.chat != testChat || source.chosen != "b" {
		t.Fatal("本地点击没有按会话选中目标")
	}
	source.chosen = ""
	for _, edit := range []func(*view){
		func(v *view) { v.host++ },
		func(v *view) { v.menu.Profile = "local" },
		func(v *view) { v.chat = "other" },
		func(v *view) { v.menu.Enabled = false },
		func(v *view) { v.menu.Models = v.menu.Models[:1] },
	} {
		now := old
		edit(&now)
		if action.apply(t.Context(), now, source) || source.chosen != "" {
			t.Fatal("过期点击不应提交")
		}
	}
	source.fail = true
	if action.apply(t.Context(), old, source) {
		t.Fatal("保存失败不得显示切换成功")
	}
}

func TestGrokBuildOnlyLaunchedWindow(t *testing.T) {
	for _, tc := range []struct {
		pid          uint32
		class, title string
		ok           bool
	}{
		{93, "Chrome_WidgetWin_1", "Grok Build 3.34.14", true},
		{93, "Chrome_WidgetWin_1", "Grok Build", true},
		{39, "Chrome_WidgetWin_1", "Grok Build 3.34.14", false},
		{93, "Chrome_WidgetWin_1", "Cursor", false},
		{93, "Chrome_WidgetWin_1", "Grok Build 别的窗口", false},
		{93, "Other", "Grok Build 3.34.14", false},
	} {
		if matchesMainWindow(93, tc.pid, tc.class, tc.title) != tc.ok {
			t.Errorf("窗口判断有误 %v", tc)
		}
	}
}
