//go:build windows && (amd64 || arm64)

package grokpicker

import (
	"runtime"
	"testing"

	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

func TestGrokBuildButtonLifecycle(t *testing.T) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	root := w32.CreateWindowEx(w32.WS_EX_NOACTIVATE|w32.WS_EX_TOOLWINDOW, windows.StringToUTF16Ptr("STATIC"), nil, w32.WS_POPUP, -30000, 0, 1, 1, 0, 0, 0, nil)
	if root == 0 {
		t.Fatal("没有创建隔离测试窗口")
	}
	defer w32.DestroyWindow(root)
	b := new(nativeButton)
	if !b.create(root) {
		t.Fatal("未创建辅助按钮")
	}
	defer b.destroy()
	h := b.hwnd
	if w32.IsWindowVisible(h) || w32.GetWindow(h, w32.GW_OWNER) != root || w32.GetWindowLong(h, w32.GWL_EXSTYLE)&w32.WS_EX_TOPMOST != 0 {
		t.Fatal("按钮不应主动弹出或全局置顶")
	}
	b.destroy()
	if b.hwnd != 0 || buttons[h] != nil {
		t.Fatal("按钮销毁后未释放回调")
	}
}

// 只创建进程自己的不可见控件，不枚举、不操作用户现有窗口。
func TestGrokBuildAutomationQuery(t *testing.T) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	a, err := newAutomation()
	if err != nil {
		t.Fatal(err)
	}
	defer a.close()
	makeWindow := func(parent w32.HWND, class, title string, style uint, x int) w32.HWND {
		h := w32.CreateWindowEx(w32.WS_EX_NOACTIVATE|w32.WS_EX_TOOLWINDOW, windows.StringToUTF16Ptr(class), windows.StringToUTF16Ptr(title), style, x, 10, 174, 28, parent, 0, 0, nil)
		if h == 0 {
			t.Fatal("测试窗口初始化失败")
		}
		return h
	}
	root := makeWindow(0, "STATIC", "本地选模单元测试", w32.WS_POPUP, -30000)
	defer w32.DestroyWindow(root)
	controls := []w32.HWND{
		makeWindow(root, "BUTTON", "Cursor Grok 4.6 Medium", w32.WS_CHILD|w32.WS_VISIBLE, 0),
		makeWindow(root, "BUTTON", "这台电脑 环境", w32.WS_CHILD|w32.WS_VISIBLE, 12),
		makeWindow(root, "BUTTON", "开始语音输入", w32.WS_CHILD|w32.WS_VISIBLE, 32),
		makeWindow(root, "EDIT", "不会被查询的编辑框", w32.WS_CHILD|w32.WS_VISIBLE, 62),
	}
	if w32.IsWindowVisible(root) {
		t.Fatal("测试不应显示任何窗口")
	}
	for range 2 {
		var items []control
		for _, h := range controls {
			matched, ok := a.controls(h, 1)
			if !ok {
				t.Fatal("查询隐藏控件失败")
			}
			items = append(items, matched...)
		}
		if len(items) != 2 {
			t.Fatalf("只应查询模型和环境按钮，数量=%d", len(items))
		}
		found := map[string]bool{}
		for _, c := range items {
			found[c.name] = true
		}
		if !found["这台电脑 环境"] || !found["Cursor Grok 4.6 Medium"] {
			t.Fatal("控件名称查询不一致")
		}
	}
}
