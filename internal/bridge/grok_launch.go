package bridge

import (
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strconv"
	"strings"
	"syscall"

	"cursor/internal/appdata"
	"cursor/internal/grokpicker"
)

var bundleVersion = regexp.MustCompile(`^[0-9]+\.[0-9]+\.[0-9]+([+-][a-zA-Z0-9.-]+)?$`)

// DetectCursorVersion 仅从选定客户端的固定安装目录读取版本，不执行程序或启动脚本。
func (s *WindowService) DetectCursorVersion(manualPath string) string {
	exe := s.DetectCursorPath(manualPath)
	if exe == "" {
		return ""
	}
	dir := filepath.Dir(exe)
	resources := filepath.Join(dir, "resources")
	if filepath.Base(dir) == "MacOS" {
		resources = filepath.Join(filepath.Dir(dir), "Resources")
	}
	for _, name := range []string{"product.json", "package.json"} {
		file, err := os.Open(filepath.Join(resources, "app", name))
		if err != nil {
			continue
		}
		var meta struct {
			Version string `json:"version"`
		}
		err = json.NewDecoder(io.LimitReader(file, 4<<20)).Decode(&meta)
		file.Close()
		if err == nil && bundleVersion.MatchString(meta.Version) {
			return meta.Version
		}
	}
	return ""
}

// 独立 Agent 守护进程还会读取启动环境。仅给安装了 Molten 的子进程传递本地代理，
// 不写入系统代理，不替换用户的 NODE_OPTIONS 或修改客户端目录。
func grokLaunchEnv(exe, proxyURL, caPath string, base []string) []string {
	if proxyURL == "" || caPath == "" {
		return nil
	}
	u, err := url.Parse(proxyURL)
	if err != nil || u.Scheme != "http" || u.User != nil || u.Path != "" || u.RawQuery != "" || u.Fragment != "" {
		return nil
	}
	if !net.ParseIP(u.Hostname()).IsLoopback() && !strings.EqualFold(u.Hostname(), "localhost") {
		return nil
	}
	if p, err := strconv.ParseUint(u.Port(), 10, 16); err != nil || p == 0 {
		return nil
	}
	if !hasGrokBuildEngine(exe) {
		return nil
	}

	bypass := []string{"localhost", "127.0.0.1", "::1"}
	env := make([]string, 0, len(base)+6)
	for _, item := range base {
		k, v, _ := strings.Cut(item, "=")
		switch strings.ToUpper(k) {
		case "HTTP_PROXY", "HTTPS_PROXY", "NODE_USE_ENV_PROXY", "NODE_EXTRA_CA_CERTS":
		case "NO_PROXY":
			if v != "" {
				bypass = append(bypass, v)
			}
		default:
			env = append(env, item)
		}
	}
	return append(env, "HTTP_PROXY="+proxyURL, "HTTPS_PROXY="+proxyURL, "NO_PROXY="+strings.Join(bypass, ","),
		"NODE_USE_ENV_PROXY=1", "NODE_EXTRA_CA_CERTS="+caPath)
}

func hasGrokBuildEngine(exe string) bool {
	if exe == "" {
		return false
	}
	dir := filepath.Dir(exe)
	if filepath.Base(dir) == "MacOS" {
		dir = filepath.Dir(dir)
	}
	engine := filepath.Join(dir, "resources", "app", "molten", "dist", "engine", "engine.cjs")
	info, err := os.Stat(engine)
	return err == nil && info.Mode().IsRegular()
}

func (s *WindowService) launchEditor(path, workspaceDir string) error {
	s.mu.RLock()
	preflight := s.cursorLaunchPreflight
	app, models := s.app, s.grokModels
	s.mu.RUnlock()
	if preflight != nil {
		proxyURL, err := preflight()
		if err != nil {
			return err
		}
		if app != nil && app.Context().Err() != nil {
			return errors.New("助手正在退出，已取消启动")
		}
		if env := grokLaunchEnv(path, proxyURL, appdata.CACertFilePath(), os.Environ()); env != nil {
			cmd := exec.Command(path)
			cmd.Env = env
			if workspaceDir != "" {
				cmd.Args = append(cmd.Args, workspaceDir)
			}
			if err := cmd.Start(); err != nil {
				// Windows 的“以管理员身份运行”需要由原有 ShellExecute 弹出 UAC。
				const elevationRequired = syscall.Errno(740)
				if runtime.GOOS == "windows" && errors.Is(err, elevationRequired) {
					return launchCursorProcess(path, workspaceDir)
				}
				return err
			}
			if app != nil && models != nil {
				grokpicker.Track(app.Context(), uint32(cmd.Process.Pid), path, models, s.OpenModelConfigWindow)
			}
			return cmd.Process.Release()
		}
	}
	return launchCursorProcess(path, workspaceDir)
}
