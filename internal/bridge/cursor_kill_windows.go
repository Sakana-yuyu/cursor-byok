//go:build windows

package bridge

import (
	"fmt"
	"os/exec"
	"strings"

	"cursor/internal/cursor"
	"cursor/internal/processutil"
)

// 新版独立客户端由窗口自行处理退出。仅旧版 Cursor 沿用原有的进程树退出逻辑。
func closeCursorProcesses(executable string) error {
	if cursor.HasGrokBuildProfile() || hasGrokBuildEngine(executable) {
		return requestGrokBuildClose(executable)
	}
	cmd := exec.Command("taskkill", "/F", "/IM", "Cursor.exe", "/T")
	processutil.HideWindow(cmd)
	out, err := cmd.CombinedOutput()
	// taskkill 在「没有匹配进程」时也会返回错误码，这不算失败。
	if err != nil {
		lower := strings.ToLower(string(out))
		// 这些文案表示「没有找到对应进程」，视为已无可结束的进程。
		if strings.Contains(lower, "not found") ||
			strings.Contains(lower, "no tasks") ||
			strings.Contains(lower, "找不到") ||
			strings.Contains(lower, "没有") {
			return nil
		}
		return fmt.Errorf("taskkill 失败: %w, output: %s", err, strings.TrimSpace(string(out)))
	}
	return nil
}
