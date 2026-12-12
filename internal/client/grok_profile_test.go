package client

import (
	"database/sql"
	"encoding/json"
	"errors"
	"net"
	"os"
	"path/filepath"
	"testing"

	"cursor/internal/cursor"
	local "cursor/internal/runtime"
)

// 只使用临时目录、合成登录和旧助手标记，未接触桌面用户的登录库。
func TestGrokBuildProfileAccountRecovery(t *testing.T) {
	backup, err := json.Marshal(map[string]string{
		"cursorAuth/accessToken":  "saved-session",
		"cursorAuth/refreshToken": "saved-refresh",
		"cursorAuth/cachedEmail":  "saved@example.invalid",
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, current, want string
		journal             []byte
	}{
		{"存在旧版占位和原账号", local.InjectAuthToken, "saved-session", backup},
		{"用户中途切换账号", "new-session", "new-session", backup},
		{"用户已经退出", "", "", backup},
		{"没有备份", "original-access", "original-access", nil},
		{"无可用登录", local.InjectAuthToken, local.InjectAuthToken, []byte("{}")},
		{"不能从损坏的备份恢复", local.InjectAuthToken, local.InjectAuthToken, []byte("{")},
		{"只有邮箱不足以恢复登录", local.InjectAuthToken, local.InjectAuthToken, []byte(`{"cursorAuth/cachedEmail":"test@example.invalid"}`)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			service, _, path := startupTestService(t, startupTestAddress(t))
			if err := os.MkdirAll(filepath.Join(os.Getenv("HOME"), ".grok", "build-desktop"), 0700); err != nil {
				t.Fatal(err)
			}
			cfg, err := service.LoadUserConfig()
			if err != nil {
				t.Fatal(err)
			}
			cfg.Routing.GrokBuildProfile = "local"
			if err = service.SaveUserConfig(cfg); err != nil {
				t.Fatal(err)
			}
			assertStartupOriginalAuth(t, path)
			if _, err = os.Stat(cursor.CursorAuthBackupPath()); !os.IsNotExist(err) {
				t.Fatal("切换本地资料不能另存登录")
			}
			db, err := sql.Open("sqlite", path)
			if err != nil {
				t.Fatal(err)
			}
			defer db.Close()
			if tc.current == "" {
				_, err = db.Exec("DELETE FROM ItemTable WHERE key LIKE 'cursorAuth/%'")
			} else {
				_, err = db.Exec("UPDATE ItemTable SET value=? WHERE key='cursorAuth/accessToken'", tc.current)
			}
			if err != nil {
				t.Fatal(err)
			}
			if tc.journal != nil {
				if err = os.MkdirAll(filepath.Dir(cursor.CursorAuthBackupPath()), 0700); err != nil {
					t.Fatal(err)
				}
				if err = os.WriteFile(cursor.CursorAuthBackupPath(), tc.journal, 0600); err != nil {
					t.Fatal(err)
				}
			}
			cfg.Routing.GrokBuildProfile = "account"
			if err = service.SaveUserConfig(cfg); err != nil {
				t.Fatal(err)
			}
			var got string
			err = db.QueryRow("SELECT value FROM ItemTable WHERE key='cursorAuth/accessToken'").Scan(&got)
			if tc.want == "" {
				if !errors.Is(err, sql.ErrNoRows) {
					t.Fatal("已退出的用户被自动登录")
				}
			} else if err != nil || got != tc.want {
				t.Fatal("切回原账号时恢复目标不正确")
			}
			if tc.want == "saved-session" {
				var email, refresh string
				if err = db.QueryRow("SELECT value FROM ItemTable WHERE key='cursorAuth/cachedEmail'").Scan(&email); err != nil || email != "saved@example.invalid" {
					t.Fatal("未同步还原原账号邮箱")
				}
				if err = db.QueryRow("SELECT value FROM ItemTable WHERE key='cursorAuth/refreshToken'").Scan(&refresh); err != nil || refresh != "saved-refresh" {
					t.Fatal("未同步还原原账号会话")
				}
			}
		})
	}
}

func TestGrokBuildNewDeviceSessionSurvivesProfileSwitch(t *testing.T) {
	service, _, path := startupTestService(t, startupTestAddress(t))
	if err := os.MkdirAll(filepath.Join(os.Getenv("HOME"), ".grok", "build-desktop"), 0700); err != nil {
		t.Fatal(err)
	}
	file := cursor.CursorAuthBackupPath()
	if err := os.MkdirAll(filepath.Dir(file), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(file, []byte(`{"cursorAuth/accessToken":"old","cursorAuth/refreshToken":"old-refresh"}`), 0600); err != nil {
		t.Fatal(err)
	}
	db, err := sql.Open("sqlite", path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	// 旧助手备份之后，用户已完成新的官方设备登录。
	current := map[string]string{
		"cursorAuth/accessToken":  "current",
		"cursorAuth/refreshToken": "current-refresh",
		"cursorAuth/cachedEmail":  "current@example.invalid",
		"cursorAuth/dpopKey":      "test-device",
		"cursorAuth/dpopJkt":      "test-binding",
	}
	for k, v := range current {
		if _, err := db.Exec("INSERT OR REPLACE INTO ItemTable(key,value) VALUES(?,?)", k, v); err != nil {
			t.Fatal(err)
		}
	}
	cfg, err := service.LoadUserConfig()
	if err != nil {
		t.Fatal(err)
	}
	for _, profile := range []string{"local", "account"} {
		cfg.Routing.GrokBuildProfile = profile
		if err := service.SaveUserConfig(cfg); err != nil {
			t.Fatal(err)
		}
		if _, err := service.StopProxy(); err != nil {
			t.Fatal(err)
		}
		for k, want := range current {
			var got string
			if err := db.QueryRow("SELECT value FROM ItemTable WHERE key = ?", k).Scan(&got); err != nil || got != want {
				t.Errorf("%s 资料切换或停止服务破坏了登录字段 %s", profile, k)
			}
		}
	}
}

func TestGrokBuildProfileFirstLaunchPreservesLogin(t *testing.T) {
	occupied, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer occupied.Close()
	service, _, path := startupTestService(t, occupied.Addr().String())
	cfg, err := service.LoadUserConfig()
	if err != nil {
		t.Fatal(err)
	}
	cfg.Routing.GrokBuildProfile = "local"
	if err = service.SaveUserConfig(cfg); err != nil {
		t.Fatal(err)
	}
	// 已占用的临时端口使启动在修改系统证书前终止。
	if _, err = service.StartProxy(); err == nil {
		t.Fatal("应出现测试端口冲突")
	}
	if _, err = os.Stat(cursor.CursorAuthBackupPath()); !os.IsNotExist(err) {
		t.Fatal("Grok Build 首次启动不应走旧版账号注入和备份流程")
	}
	assertStartupOriginalAuth(t, path)
}
