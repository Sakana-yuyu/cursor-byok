package app

import (
	"context"

	"github.com/wailsapp/wails/v3/pkg/application"
)

// 保留 Wails 的 HTTP 绑定。默认事件分发会带着窗口表读锁等待界面线程，
// 而退出时界面线程需要窗口表写锁。GetAll 先复制窗口列表，再在锁外调用窗口。
type desktopTransport struct {
	*application.HTTPTransport
}

var _ application.WailsEventListener = (*desktopTransport)(nil)

func (*desktopTransport) DispatchWailsEvent(event *application.CustomEvent) {
	app := application.Get()
	dispatchToWindows(app.Context(), app.Window.GetAll, event)
}

func dispatchToWindows(ctx context.Context, snapshot func() []application.Window, event *application.CustomEvent) {
	if ctx.Err() != nil || event.IsCancelled() {
		return
	}
	for _, window := range snapshot() {
		if ctx.Err() != nil || event.IsCancelled() {
			return
		}
		window.DispatchWailsEvent(event)
	}
}
