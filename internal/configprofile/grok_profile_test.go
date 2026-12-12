package configprofile

import (
	"testing"

	"cursor/internal/backend/server/config"
)

func TestGrokBuildProfileImport(t *testing.T) {
	current := config.DefaultConfig()
	current.Routing.GrokBuildMode = "connected"
	current.Routing.GrokBuildModelID = "original"
	route := current.Routing
	route.GrokBuildProfile = "local"
	route.GrokBuildLocalModelID = "second"
	domains := []string{"routing"}
	imported := profilePayload{Routing: &route}
	if changes := diffPayload(current, imported, domains); len(changes) != 2 {
		t.Fatalf("缺少资料变更预览 %+v", changes)
	}
	next := mergeConfig(current, imported, domains)
	if next.Routing.GrokBuildProfile != "local" || next.Routing.GrokBuildLocalModelID != "second" || next.Routing.GrokBuildModelID != "original" {
		t.Fatal("导入时混合了两份模型设置")
	}
	route.GrokBuildProfile = ""
	route.GrokBuildLocalModelID = ""
	if changes := diffPayload(next, imported, domains); len(changes) != 0 {
		t.Fatal("旧配置不应清空新字段")
	}
	old := mergeConfig(next, imported, domains)
	if old.Routing.GrokBuildProfile != "local" || old.Routing.GrokBuildLocalModelID != "second" {
		t.Fatal("旧配置清空了本地资料")
	}
}
