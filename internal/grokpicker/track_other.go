//go:build !windows || (!amd64 && !arm64)

package grokpicker

import "context"

// 其他平台保留客户端原生菜单和现有对话指令，不在外部窗口放置按钮。
func Track(context.Context, uint32, string, Source, func()) {}
