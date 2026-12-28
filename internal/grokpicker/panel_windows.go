//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"encoding/json"
	"time"
	"unsafe"

	"github.com/google/uuid"
	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/w32"
)

// 一个受跟踪的客户端至多拥有一个选模窗。事件只接受该窗发来的本次选择。
type popupPanel struct {
	win    *application.WebviewWindow
	stop   func()
	ready  bool
	token  string
	opened time.Time
}

func (p *popupPanel) handle() w32.HWND {
	if p.win == nil {
		return 0
	}
	return w32.HWND(uintptr(p.win.NativeWindow()))
}

// 新建的 WebView2 即使尚未显示，也可能在加载时短暂取得焦点。
// 只有此次点击的宿主与菜单之间可以交接焦点，切到其他程序仍然取消。
func panelHasFocus(foreground, host, panel w32.HWND) bool {
	if foreground != host && foreground != panel {
		foreground = rootWindow(foreground)
	}
	return foreground != 0 && (foreground == host || foreground == panel)
}

func (b *nativeButton) preparePanel() {
	if p := b.panel; p != nil && p.ready && !w32.IsWindow(p.handle()) {
		p.stop()
		b.panel = nil
	}
	if b.panel != nil || application.Get() == nil {
		return
	}
	app := application.Get()
	name := "grok-picker-" + uuid.NewString()
	p := &popupPanel{}
	b.panel = p
	p.stop = app.Event.On("grok-picker:action", func(e *application.CustomEvent) {
		if e.Sender != name {
			return
		}
		raw, ok := e.Data.(string)
		if !ok || len(raw) > 512 {
			return
		}
		a := panelAction{Index: -1, Level: -1}
		if json.Unmarshal([]byte(raw), &a) != nil {
			return
		}
		application.InvokeAsync(func() {
			if b.panel != p {
				return
			}
			if a.Kind == "ready" {
				p.ready = true
				if b.open {
					b.showPanel()
				}
				return
			}
			if !b.open || a.Token == "" || a.Token != p.token {
				return
			}
			b.handlePanel(a)
		})
	})
	p.win = app.Window.NewWithOptions(application.WebviewWindowOptions{
		Name: name, Title: tr("local"), URL: "/grok-picker.html",
		Width: 493, Height: 294, Frameless: true, DisableResize: true, Hidden: true,
		BackgroundType:      application.BackgroundTypeTransparent,
		BackgroundColour:    application.RGBA{Alpha: 0},
		MinimiseButtonState: application.ButtonDisabled, MaximiseButtonState: application.ButtonDisabled, CloseButtonState: application.ButtonDisabled,
		Windows: application.WindowsWindow{
			HiddenOnTaskbar: true, DisableFramelessWindowDecorations: true,
			// 保留工具窗口和透明背景，去掉默认的 NOACTIVATE，搜索框才能接收键盘输入。
			ExStyle: w32.WS_EX_TOOLWINDOW | w32.WS_EX_LAYERED | w32.WS_EX_CONTROLPARENT,
		},
	})
}

func (b *nativeButton) popup() {
	if b.open || !b.view.current() || !w32.IsWindowVisible(b.hwnd) {
		return
	}
	// 用户点击后才创建面板，避免预加载隐藏窗口夺走输入框焦点。
	b.preparePanel()
	if b.panel == nil {
		return
	}
	b.open = true
	b.panel.opened = time.Now()
	b.panel.token = uuid.NewString()
	if b.panel.ready {
		b.showPanel()
	}
}

func (b *nativeButton) showPanel() {
	p := b.panel
	button := w32.GetWindowRect(b.hwnd)
	info := w32.MONITORINFO{}
	info.CbSize = uint32(unsafe.Sizeof(info))
	h := p.handle()
	if b.hwnd == 0 || h == 0 || !w32.IsWindow(h) || !panelHasFocus(w32.GetForegroundWindow(), b.view.host, h) ||
		!w32.GetMonitorInfo(w32.MonitorFromRect(button, w32.MONITOR_DEFAULTTONEAREST), &info) {
		b.closePanel(false)
		return
	}
	box, above, left := panelBounds(rectangle(&info.RcWork), rectangle(button), int(w32.GetDpiForWindow(b.hwnd)), len(b.view.menu.Models))
	if box.Empty() || !w32.SetWindowPos(h, w32.HWND_TOP, box.Min.X, box.Min.Y, box.Dx(), box.Dy(), w32.SWP_NOACTIVATE|w32.SWP_NOOWNERZORDER) {
		b.closePanel(false)
		return
	}
	data := panelSnapshot(b.view.menu, b.view.chat != "")
	data.Token, data.Above, data.Left, data.Dark = p.token, above, left, b.dark
	p.win.EmitEvent("grok-picker:open", data)
	p.opened = time.Now()
	p.win.Show()
	p.win.Focus()
	w32.InvalidateRect(b.hwnd, nil, false)
}

func (b *nativeButton) closePanel(restore bool) {
	p := b.panel
	if !b.open || p == nil {
		return
	}
	b.open = false
	p.token = ""
	if restore && foregroundRoot() == p.handle() && w32.IsWindowVisible(b.view.host) {
		w32.SetForegroundWindow(b.view.host)
	}
	p.win.Hide()
	if b.hwnd != 0 {
		w32.InvalidateRect(b.hwnd, nil, false)
	}
}

func (b *nativeButton) checkPanel() {
	p := b.panel
	if p == nil {
		return
	}
	if !w32.IsWindowVisible(b.view.host) || w32.IsWindowMinimised(b.view.host) || rectangle(w32.GetWindowRect(b.view.host)) != b.view.bounds {
		b.closePanel(false)
		return
	}
	if !p.ready {
		if time.Since(p.opened) > 4*time.Second || !panelHasFocus(w32.GetForegroundWindow(), b.view.host, p.handle()) {
			b.closePanel(false)
		}
		return
	}
	if time.Since(p.opened) > 220*time.Millisecond && foregroundRoot() != p.handle() {
		b.closePanel(false)
	}
}

func (b *nativeButton) handlePanel(a panelAction) {
	if a.Kind == "dismiss" {
		b.closePanel(true)
		return
	}
	if foregroundRoot() != b.panel.handle() {
		b.closePanel(false)
		return
	}
	if a.Kind == "more" {
		b.closePanel(false)
		if b.more != nil {
			b.more()
		}
		return
	}
	v := b.view
	target, ok := a.selection(v.menu)
	b.closePanel(true)
	if !ok || b.hwnd == 0 {
		return
	}
	if target.ID == "" && v.chat != "" && v.menu.OverrideID == "" {
		return
	}
	select {
	case b.choices <- choice{from: v, target: target}:
	default:
	}
}
