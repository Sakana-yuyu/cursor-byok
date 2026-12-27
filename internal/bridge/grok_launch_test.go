package bridge

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestGrokBuildVersionFromSelectedInstall(t *testing.T) {
	root := t.TempDir()
	s := &WindowService{}
	write := func(path, data string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	exe := filepath.Join(root, "Cursor.exe")
	app := filepath.Join(root, "resources", "app")
	write(exe, "")
	write(filepath.Join(app, "package.json"), `{"version":"3.36.3"}`)
	write(filepath.Join(app, "product.json"), `{"version":"3.36.4"}`)
	if v := s.DetectCursorVersion(root); v != "3.36.4" {
		t.Fatalf("安装目录的版本不正确 %q", v)
	}
	write(filepath.Join(app, "product.json"), `{"version":"invalid"}`)
	if v := s.DetectCursorVersion(exe); v != "3.36.3" {
		t.Fatalf("回退版本不正确 %q", v)
	}
	if s.DetectCursorVersion(filepath.Join(root, "missing.exe")) != "" {
		t.Fatal("路径无效时不应回退到默认安装")
	}
}

func TestGrokBuildLaunchEnvironment(t *testing.T) {
	root := t.TempDir()
	exe := filepath.Join(root, "Cursor.exe")
	engine := filepath.Join(root, "resources", "app", "molten", "dist", "engine", "engine.cjs")
	if err := os.MkdirAll(filepath.Dir(engine), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(engine, nil, 0600); err != nil {
		t.Fatal(err)
	}
	base := []string{"keep=ok", "HTTPS_PROXY=http://previous", "https_proxy=http://previous", "NO_PROXY=example.org", "NODE_OPTIONS=--trace-warnings"}
	env := grokLaunchEnv(exe, "http://127.0.0.1:18080", "test-ca.crt", base)
	vars := map[string]string{}
	for _, kv := range env {
		k, v, _ := strings.Cut(kv, "=")
		vars[k] = v
		if strings.Contains(v, "previous") {
			t.Fatal("旧 HTTPS 代理仍覆盖本地代理")
		}
	}
	if vars["keep"] != "ok" || vars["NODE_OPTIONS"] != "--trace-warnings" || vars["HTTPS_PROXY"] != "http://127.0.0.1:18080" || vars["NODE_EXTRA_CA_CERTS"] != "test-ca.crt" || !strings.Contains(vars["NO_PROXY"], "127.0.0.1") || !strings.Contains(vars["NO_PROXY"], "example.org") {
		t.Fatal("子进程没有继承预期网络环境")
	}
	if base[1] != "HTTPS_PROXY=http://previous" {
		t.Fatal("修改了父进程环境")
	}
	for _, addr := range []string{"", "http://external.invalid:8080", "https://127.0.0.1:18080", "http://user@localhost:1234", "http://127.0.0.1:80/path"} {
		if env := grokLaunchEnv(exe, addr, "test-ca.crt", base); env != nil {
			t.Fatalf("不应接管地址 %q", addr)
		}
	}
	if env := grokLaunchEnv(filepath.Join(root, "old", "Cursor.exe"), "http://127.0.0.1:18080", "test-ca.crt", base); env != nil {
		t.Fatal("旧客户端启动环境应保持原样")
	}
}
