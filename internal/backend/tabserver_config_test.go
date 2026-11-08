// tabserver_config_test.go 验证 tab 服务转发地址的配置覆盖与默认回退
//（上游 issue #254：baseURL 由硬编码常量改为可配置）。
package backend

import (
	"testing"

	serverconfig "cursor/internal/backend/server/config"
)

func TestTabServerBaseURLDefaultsAndOverride(t *testing.T) {
	defer applyTabServerBaseURL(serverconfig.Config{})

	applyTabServerBaseURL(serverconfig.Config{})
	if got := currentTabServerBaseURL(); got != defaultTabServerBaseURL {
		t.Fatalf("default base url = %q, want %q", got, defaultTabServerBaseURL)
	}

	applyTabServerBaseURL(serverconfig.Config{TabServer: serverconfig.TabServerConfig{BaseURL: "http://127.0.0.1:9999"}})
	if got := currentTabServerBaseURL(); got != "http://127.0.0.1:9999" {
		t.Fatalf("configured base url = %q, want override", got)
	}

	// 空白值回退默认（normalize 只修剪，默认回退发生在应用侧）
	applyTabServerBaseURL(serverconfig.Config{TabServer: serverconfig.TabServerConfig{BaseURL: "   "}})
	if got := currentTabServerBaseURL(); got != defaultTabServerBaseURL {
		t.Fatalf("blank base url = %q, want default fallback", got)
	}
}
