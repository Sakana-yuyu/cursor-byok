package app

import (
	"context"
	"testing"

	"github.com/wailsapp/wails/v3/pkg/application"
)

type eventWindow struct {
	application.Window
	receive func(*application.CustomEvent)
}

func (w eventWindow) DispatchWailsEvent(event *application.CustomEvent) {
	w.receive(event)
}

func TestDesktopEventShutdownAndCancellation(t *testing.T) {
	for _, mode := range []string{"正常", "退出", "取消事件"} {
		t.Run(mode, func(t *testing.T) {
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			event := &application.CustomEvent{Name: "user-config:changed"}
			var snapshots, deliveries int
			window := eventWindow{receive: func(got *application.CustomEvent) {
				if got != event {
					t.Fatal("分发时不能替换事件")
				}
				deliveries++
				switch mode {
				case "退出":
					cancel()
				case "取消事件":
					got.Cancel()
				}
			}}
			snapshot := func() []application.Window {
				snapshots++
				return []application.Window{window, window}
			}
			dispatchToWindows(ctx, snapshot, event)
			want := 1
			if mode == "正常" {
				want = 2
			}
			if snapshots != 1 || deliveries != want {
				t.Fatalf("窗口快照次数 %d，收到事件 %d 次，期望 %d 次", snapshots, deliveries, want)
			}
			cancel()
			dispatchToWindows(ctx, snapshot, &application.CustomEvent{Name: "update:error"})
			if snapshots != 1 {
				t.Fatal("退出期间的更新通知不得再次获取窗口表")
			}
		})
	}
}
