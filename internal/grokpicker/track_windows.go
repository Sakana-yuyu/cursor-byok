//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"context"
	"image"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"time"

	"cursor/internal/logger"
	local "cursor/internal/runtime"
	"cursor/internal/safego"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

type view struct {
	anchor
	host   w32.HWND
	bounds image.Rectangle
	menu   local.GrokBuildMenu
	seen   time.Time
}

type choice struct {
	from   view
	target local.GrokBuildChoice
}

func (c choice) apply(ctx context.Context, now view, models Source) bool {
	if now.host == 0 || c.from.host != now.host || !canChoose(c.from.anchor, c.from.menu, now.anchor, now.menu, c.target.ID) || !now.menu.Accepts(c.target) {
		return false
	}
	return models.ChooseGrokBuildModel(ctx, c.from.menu.Scope(now.chat), c.target) == nil
}

var mainTitle = regexp.MustCompile(`^Grok Build( [0-9]+(\.[0-9]+){1,3})?$`)
var getAncestor = user32.NewProc("GetAncestor")

// WebView2 搜索框与选项会把前台临时交给渲染子窗口。只沿父子关系回溯，独立对话框不能代替宿主。
func rootWindow(h w32.HWND) w32.HWND {
	if h == 0 {
		return 0
	}
	const gaRoot = 2
	root, _, _ := getAncestor.Call(uintptr(h), gaRoot)
	return w32.HWND(root)
}

func foregroundRoot() w32.HWND {
	return rootWindow(w32.GetForegroundWindow())
}

func matchesMainWindow(expected, pid uint32, class, title string) bool {
	return expected != 0 && expected == pid && class == "Chrome_WidgetWin_1" && mainTitle.MatchString(title)
}

func foreground(pid uint32) w32.HWND {
	h := foregroundRoot()
	var actual uint32
	if h == 0 {
		return 0
	}
	if _, err := windows.GetWindowThreadProcessId(windows.HWND(h), &actual); err != nil || actual != pid {
		return 0
	}
	if !matchesMainWindow(pid, actual, w32.GetClassName(h), strings.TrimSpace(w32.GetWindowText(h))) || !w32.IsWindowVisible(h) || !w32.IsWindowEnabled(h) || w32.IsWindowMinimised(h) || w32.GetWindow(h, w32.GW_OWNER) != 0 {
		return 0
	}
	return h
}

// 仅跟随本次带本地代理启动的进程。持有进程句柄防止退出后复用 PID。
func Track(ctx context.Context, pid uint32, executable string, models Source, more func()) {
	if pid == 0 || !strings.EqualFold(filepath.Base(executable), "Cursor.exe") || models == nil {
		return
	}
	h, err := windows.OpenProcess(windows.SYNCHRONIZE|windows.PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
	if err != nil {
		return
	}
	var path [1024]uint16
	n := uint32(len(path))
	if windows.QueryFullProcessImageName(h, 0, &path[0], &n) != nil || !strings.EqualFold(filepath.Clean(windows.UTF16ToString(path[:n])), filepath.Clean(executable)) {
		windows.CloseHandle(h)
		return
	}
	safego.Go("grok:composer-picker", func() {
		defer windows.CloseHandle(h)
		watch(ctx, h, pid, models, more)
	})
}

// UIA 在独立的 COM 线程上查询，绘制和菜单均由助手自身的窗口线程负责。
func watch(ctx context.Context, h windows.Handle, pid uint32, models Source, more func()) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	var a *automation
	defer func() {
		if a != nil {
			a.close()
		}
	}()
	button := &nativeButton{choices: make(chan choice, 1), more: more}
	defer func() {
		if ctx.Err() == nil {
			application.InvokeAsync(button.destroy)
		}
	}()
	timer := time.NewTimer(0)
	defer timer.Stop()
	visible := false
	for {
		var selection choice
		select {
		case <-ctx.Done():
			return
		case selection = <-button.choices:
			// 跨进程切换焦点时会短暂没有前台窗口，待焦点稳定后重新验证进程、会话和菜单。
			for attempt := 0; attempt < 5 && foregroundRoot() == 0; attempt++ {
				select {
				case <-ctx.Done():
					return
				case <-time.After(20 * time.Millisecond):
				}
			}
		case <-timer.C:
		}
		if state, err := windows.WaitForSingleObject(h, 0); err != nil || state != uint32(windows.WAIT_TIMEOUT) {
			return
		}
		var next view
		if target := foreground(pid); target != 0 {
			menu := models.GrokBuildMenu("")
			if menu.Enabled && len(menu.Models) > 0 {
				if a == nil {
					var err error
					a, err = newAutomation()
					if err != nil {
						logger.Warnf("Grok Build 本地选模无法读取控件 %v", err)
						return
					}
				}
				next = a.inspect(target, models)
			}
		}
		failed := false
		if selection.from.host != 0 {
			failed = !selection.apply(ctx, next, models)
			if next.host != 0 {
				next.menu = models.GrokBuildMenu(next.chat)
			}
		}
		if ctx.Err() != nil {
			return
		}
		if visible || next.host != 0 {
			application.InvokeAsync(func() { button.refresh(next, failed) })
		}
		visible = next.host != 0
		if visible {
			timer.Reset(300 * time.Millisecond)
		} else {
			timer.Reset(550 * time.Millisecond)
		}
	}
}

func (a *automation) inspect(host w32.HWND, models Source) view {
	bounds := rectangle(w32.GetWindowRect(host))
	items, ok := a.controls(host, treeDescendants)
	if !ok || host != foregroundRoot() || bounds != rectangle(w32.GetWindowRect(host)) {
		return view{}
	}
	place, ok := locate(bounds, items)
	if !ok {
		return view{}
	}
	menu := models.GrokBuildMenu(place.chat)
	if !menu.Enabled || len(menu.Models) == 0 {
		return view{}
	}
	return view{anchor: place, host: host, bounds: bounds, menu: menu, seen: time.Now()}
}
