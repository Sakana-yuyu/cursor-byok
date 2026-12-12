//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"image"
	"time"
	"unsafe"

	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

var (
	user32        = windows.NewLazySystemDLL("user32.dll")
	gdi32         = windows.NewLazySystemDLL("gdi32.dll")
	setButtonProc = user32.NewProc("SetWindowLongPtrW")
	setRegion     = user32.NewProc("SetWindowRgn")
	roundedRegion = gdi32.NewProc("CreateRoundRectRgn")
	fillRegion    = gdi32.NewProc("FillRgn")
	// 仅在 Wails 窗口线程中读写。只处理助手自己创建的按钮。
	buttons    = map[w32.HWND]*nativeButton{}
	buttonProc = windows.NewCallback(buttonMessage)
)

type nativeButton struct {
	panel                      *popupPanel
	more                       func()
	hwnd                       w32.HWND
	previous                   uintptr
	view                       view
	choices                    chan choice
	label                      string
	hover, pressed, open, dark bool
	revealUntil, failedUntil   time.Time
}

func (b *nativeButton) create(owner w32.HWND) bool {
	b.hwnd = w32.CreateWindowEx(w32.WS_EX_TOOLWINDOW|w32.WS_EX_NOACTIVATE, windows.StringToUTF16Ptr("BUTTON"), nil,
		w32.WS_POPUP, 0, 0, 0, 0, owner, 0, 0, nil)
	if b.hwnd == 0 {
		return false
	}
	// 依赖版本的 w32.SetWindowLongPtr 实际调用 32 位 SetWindowLongW，无法设置 64 位回调。
	index := w32.GWLP_WNDPROC
	b.previous, _, _ = setButtonProc.Call(b.hwnd, uintptr(index), buttonProc)
	if b.previous == 0 {
		w32.DestroyWindow(b.hwnd)
		b.hwnd = 0
		return false
	}
	buttons[b.hwnd] = b
	return true
}

func (b *nativeButton) destroy() {
	if p := b.panel; p != nil {
		b.panel = nil
		b.open = false
		p.stop()
		p.win.Close()
	}
	if b.hwnd != 0 {
		w32.DestroyWindow(b.hwnd)
	}
}

func (b *nativeButton) hide() {
	if b.hwnd != 0 && w32.IsWindowVisible(b.hwnd) {
		w32.KillTimer(b.hwnd, 1)
		w32.ShowWindow(b.hwnd, w32.SW_HIDE)
	}
	b.hover = false
	b.pressed = false
}

func (v view) current() bool {
	return v.host != 0 && time.Since(v.seen) < time.Second && w32.GetForegroundWindow() == v.host && w32.IsWindowVisible(v.host) && w32.IsWindowEnabled(v.host) && rectangle(w32.GetWindowRect(v.host)) == v.bounds
}

func (b *nativeButton) refresh(next view, failed bool) {
	if b.open {
		return
	}
	if !next.current() || time.Now().Before(b.revealUntil) {
		b.hide()
		return
	}
	if b.hwnd != 0 && b.view.host != next.host {
		b.destroy()
	}
	if b.hwnd == 0 && !b.create(next.host) {
		return
	}
	if failed {
		b.failedUntil = time.Now().Add(2200 * time.Millisecond)
	}
	label := buttonText(next.menu, next.chat != "")
	if time.Now().Before(b.failedUntil) {
		label = tr("failed")
	}
	reposition := b.view.box != next.box || !w32.IsWindowVisible(b.hwnd)
	b.view = next
	redraw := reposition || b.label != label
	if redraw {
		b.label = label
		b.dark = darkTheme()
		w32.SetWindowText(b.hwnd, tr("local")+" · "+label)
	}
	if reposition {
		r := next.box
		radius := max(r.Dy()/2, 6)
		mask, _, _ := roundedRegion.Call(0, 0, uintptr(r.Dx()+1), uintptr(r.Dy()+1), uintptr(radius), uintptr(radius))
		if mask != 0 {
			if ok, _, _ := setRegion.Call(b.hwnd, mask, 0); ok == 0 {
				w32.DeleteObject(mask)
			}
		}
		if !w32.SetWindowPos(b.hwnd, w32.HWND_TOP, r.Min.X, r.Min.Y, r.Dx(), r.Dy(), w32.SWP_NOACTIVATE|w32.SWP_SHOWWINDOW|w32.SWP_NOOWNERZORDER) {
			b.hide()
			return
		}
		w32.SetTimer(b.hwnd, 1, 60, 0)
	}
	if redraw {
		w32.InvalidateRect(b.hwnd, nil, false)
	}
	b.preparePanel()
}

func buttonMessage(hwnd w32.HWND, msg uint32, w, l uintptr) uintptr {
	b := buttons[hwnd]
	if b == nil {
		return w32.DefWindowProc(hwnd, msg, w, l)
	}
	switch msg {
	case w32.WM_NCDESTROY:
		delete(buttons, hwnd)
		b.hwnd = 0
	case w32.WM_MOUSEACTIVATE:
		return 3 // MA_NOACTIVATE，悬停或按下按钮不会改变草稿焦点。
	case w32.WM_SETCURSOR:
		w32.SetCursor(w32.LoadCursorWithResourceID(0, w32.IDC_HAND))
		return 1
	case w32.WM_MOUSEMOVE:
		if !b.hover {
			b.hover = true
			event := w32.TRACKMOUSEEVENT{DwFlags: w32.TME_LEAVE, HwndTrack: hwnd}
			event.CbSize = uint32(unsafe.Sizeof(event))
			w32.TrackMouseEvent(&event)
			w32.InvalidateRect(hwnd, nil, false)
		}
		return 0
	case w32.WM_MOUSELEAVE:
		b.hover = false
		w32.InvalidateRect(hwnd, nil, false)
		return 0
	case w32.WM_LBUTTONDOWN:
		if b.view.current() {
			b.pressed = true
			w32.SetCapture(hwnd)
		}
		return 0
	case w32.WM_CAPTURECHANGED, w32.WM_CANCELMODE:
		b.pressed = false
		return 0
	case w32.WM_LBUTTONUP:
		if b.pressed {
			b.pressed = false
			w32.ReleaseCapture()
			pt := image.Pt(int(int16(l)), int(int16(l>>16)))
			if pt.In(b.view.box.Sub(b.view.box.Min)) {
				b.popup()
			}
		}
		return 0
	case w32.WM_RBUTTONUP:
		b.revealUntil = time.Now().Add(12 * time.Second)
		b.hide()
		return 0
	case w32.BM_CLICK:
		b.popup()
		return 0
	case w32.WM_ERASEBKGND:
		return 1
	case w32.WM_PAINT:
		var ps w32.PAINTSTRUCT
		dc := w32.BeginPaint(hwnd, &ps)
		if dc != 0 {
			drawButton(dc, *w32.GetClientRect(hwnd), b.label, b.dark, b.hover || b.open)
		}
		w32.EndPaint(hwnd, &ps)
		return 0
	case w32.WM_PRINTCLIENT:
		if w != 0 {
			drawButton(w, *w32.GetClientRect(hwnd), b.label, b.dark, b.hover || b.open)
		}
		return 0
	case w32.WM_TIMER:
		if b.open {
			b.checkPanel()
		} else if !b.view.current() {
			b.hide()
		}
		return 0
	}
	return w32.CallWindowProc(b.previous, hwnd, msg, w, l)
}
