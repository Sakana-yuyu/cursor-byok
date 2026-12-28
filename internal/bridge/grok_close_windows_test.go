//go:build windows

package bridge

import (
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

// 只测试本进程离屏窗口的消息队列，不依赖本机安装客户端，也不请求关闭用户程序。
func TestGrokBuildGracefulWindowsClose(t *testing.T) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	window := func(title string, style uint) w32.HWND {
		h := w32.CreateWindowEx(w32.WS_EX_TOOLWINDOW|w32.WS_EX_NOACTIVATE, windows.StringToUTF16Ptr("STATIC"), windows.StringToUTF16Ptr(title), w32.WS_POPUP|style, -30000, -30000, 1, 1, 0, 0, 0, nil)
		if h == 0 {
			t.Fatal("无法建立测试窗口")
		}
		return h
	}
	main := window("Grok Build 3.34.14", w32.WS_VISIBLE)
	defer w32.DestroyWindow(main)
	other := window("普通编辑器", w32.WS_VISIBLE)
	defer w32.DestroyWindow(other)
	hidden := window("Grok Build", 0)
	defer w32.DestroyWindow(hidden)
	closed := func(h w32.HWND) bool {
		return w32.PeekMessage(&w32.MSG{}, h, w32.WM_CLOSE, w32.WM_CLOSE, w32.PM_REMOVE)
	}
	otherPath := filepath.Join(t.TempDir(), "Cursor.exe")
	if hasGrokBuildWindow(otherPath) || requestGrokBuildClose(otherPath) == nil || closed(main) {
		t.Fatal("不能请求关闭路径不同的进程")
	}
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	if !hasGrokBuildWindow(exe) || closed(main) {
		t.Fatal("运行状态检查必须只读，不得请求关闭")
	}
	if err := requestGrokBuildClose(exe); err != nil {
		t.Fatal(err)
	}
	if !closed(main) || closed(main) || closed(other) || closed(hidden) {
		t.Fatal("应只给可见的 Grok Build 主窗口发一次正常关闭请求")
	}
	w32.ShowWindow(main, w32.SW_HIDE)
	if hasGrokBuildWindow(exe) {
		t.Fatal("只有后台进程、普通窗口或隐藏窗口时不应提示重启 Grok Build")
	}
}
