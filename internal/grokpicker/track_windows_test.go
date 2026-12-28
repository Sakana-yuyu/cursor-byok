//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"context"
	"errors"
	"image"
	"runtime"
	"testing"

	local "cursor/internal/runtime"
	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

func TestPanelFocusDuringFirstOpen(t *testing.T) {
	if !panelHasFocus(10, 10, 0) || !panelHasFocus(11, 10, 11) {
		t.Fatal("首次点击后允许从宿主交接到新建的菜单")
	}
	if panelHasFocus(0, 10, 0) || panelHasFocus(20, 10, 11) {
		t.Fatal("前台无效或已切换到其他程序时不能弹出菜单")
	}
}

func TestPickerFocusIncludesRendererButNotOwnedPopups(t *testing.T) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	create := func(style uint, parent w32.HWND) w32.HWND {
		h := w32.CreateWindowEx(w32.WS_EX_NOACTIVATE, windows.StringToUTF16Ptr("STATIC"), nil, style,
			0, 0, 1, 1, parent, 0, 0, nil)
		if h == 0 {
			t.Fatal("无法建立离屏测试窗口")
		}
		return h
	}
	panel := create(w32.WS_POPUP, 0)
	defer w32.DestroyWindow(panel)
	child := create(w32.WS_CHILD, panel)
	renderer := create(w32.WS_CHILD, child)
	dialog := create(w32.WS_POPUP, panel)
	defer w32.DestroyWindow(dialog)
	if !panelHasFocus(renderer, 0, panel) || !panelHasFocus(renderer, panel, 0) {
		t.Fatal("焦点交给 WebView 渲染子窗口时菜单不应消失")
	}
	if panelHasFocus(dialog, panel, 0) || panelHasFocus(dialog, 0, panel) {
		t.Fatal("独立浮窗和宿主不能共享焦点授权")
	}
}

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
