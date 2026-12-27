//go:build windows

package bridge

import (
	"os"
	"path/filepath"
	"testing"
)

func TestGrokBuildLauncherResolvesOnlyCursor(t *testing.T) {
	root := t.TempDir()
	bin := filepath.Join(root, "resources", "app", "bin")
	if err := os.MkdirAll(bin, 0700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin)
	script := filepath.Join(bin, "grok-build.cmd")
	for _, name := range []string{"Other.exe", "Cursor.exe"} {
		exe := filepath.Join(root, name)
		if err := os.WriteFile(exe, nil, 0600); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(script, []byte(`"%~dp0..\..\..\`+name+`" "%~dp0..\out\cli.js" %*`), 0600); err != nil {
			t.Fatal(err)
		}
		got := findCursorExecutableOnPath()
		if name == "Other.exe" && got != "" || name == "Cursor.exe" && got != exe {
			t.Fatalf("启动器解析出错 %s", name)
		}
	}
}
