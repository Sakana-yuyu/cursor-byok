//go:build windows

package bridge

import (
	"errors"
	"path/filepath"
	"strings"
	"unsafe"

	"cursor/internal/client"
	"cursor/internal/cursor"

	"github.com/wailsapp/wails/v3/pkg/w32"
	"golang.org/x/sys/windows"
)

type grokCloseRequest struct {
	executable string
	probe      bool
	found      bool
	sent       int
}

func cursorRunningAt(executable string) bool {
	if cursor.HasGrokBuildProfile() || hasGrokBuildEngine(executable) {
		return hasGrokBuildWindow(executable)
	}
	return client.IsCursorProcessRunning()
}

// 与重启共用同一组路径、窗口可见性、标题条件，避免把渲染进程或其他安装当成已启动。
func hasGrokBuildWindow(exe string) bool {
	if strings.TrimSpace(exe) == "" {
		return false
	}
	path, err := filepath.Abs(exe)
	if err != nil {
		return false
	}
	request := &grokCloseRequest{executable: path, probe: true}
	_ = windows.EnumWindows(grokCloseCallback, unsafe.Pointer(request))
	return request.found
}

// 只向选定安装目录的可见主窗口发 WM_CLOSE。客户端处理保存对话框、取消退出和任务清理。
var grokCloseCallback = windows.NewCallback(func(hwnd windows.HWND, request *grokCloseRequest) uintptr {
	w := w32.HWND(hwnd)
	if !windows.IsWindowVisible(hwnd) || w32.GetWindow(w, w32.GW_OWNER) != 0 {
		return 1
	}
	var pid uint32
	if _, err := windows.GetWindowThreadProcessId(hwnd, &pid); err != nil || pid == 0 {
		return 1
	}
	process, err := windows.OpenProcess(windows.PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
	if err != nil {
		return 1
	}
	defer windows.CloseHandle(process)
	var path [1024]uint16
	size := uint32(len(path))
	if windows.QueryFullProcessImageName(process, 0, &path[0], &size) != nil || !strings.EqualFold(windows.UTF16ToString(path[:size]), request.executable) {
		return 1
	}
	title := strings.TrimSpace(w32.GetWindowText(w))
	if title != "Grok Build" && !strings.HasPrefix(title, "Grok Build ") {
		return 1
	}
	if request.probe {
		request.found = true
		return 0
	}
	if w32.PostMessage(w, w32.WM_CLOSE, 0, 0) {
		request.sent++
	}
	return 1
})

func requestGrokBuildClose(exe string) error {
	if strings.TrimSpace(exe) == "" {
		return errors.New("请先在设置中指定 Grok Build 的 Cursor.exe 路径")
	}
	path, err := filepath.Abs(exe)
	if err != nil {
		return err
	}
	request := &grokCloseRequest{executable: path}
	if err := windows.EnumWindows(grokCloseCallback, unsafe.Pointer(request)); err != nil {
		return err
	}
	if request.sent == 0 {
		return errors.New("未能请求关闭 Grok Build，请先保存工作并在文件菜单退出")
	}
	return nil
}
