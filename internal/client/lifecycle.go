package client

import (
	"context"
	"errors"
	"fmt"
	"net"
	"runtime"
	"strings"
	"syscall"
	"time"

	"cursor/internal/cursor"
	"cursor/internal/logger"
	"cursor/internal/mitm"
	"cursor/internal/netproxy"
	localruntime "cursor/internal/runtime"

	"github.com/wailsapp/wails/v3/pkg/application"
)

// ProxyState 定义了当前模块中的 ProxyState 类型。
type ProxyState struct {
	// ListenAddr 保留旧字段兼容前端缓存，实际值等于 proxyListenAddr。
	ListenAddr string `json:"listenAddr"`
	// Running 保留旧字段兼容前端缓存，实际值等于 proxyRunning。
	Running bool `json:"running"`
	// BackendListenAddr 表示嵌入式 backend 监听地址。
	BackendListenAddr string `json:"backendListenAddr"`
	// BackendRunning 表示嵌入式 backend 是否已启动。
	BackendRunning bool `json:"backendRunning"`
	// ProxyListenAddr 表示 MITM 代理监听地址。
	ProxyListenAddr string `json:"proxyListenAddr"`
	// ProxyRunning 表示 MITM 代理是否已启动。
	ProxyRunning bool `json:"proxyRunning"`
	// GrokBuildDetected 让首页使用当前客户端的名称，不把本机检测结果写入可同步的用户配置。
	GrokBuildDetected bool `json:"grokBuildDetected"`
	// CursorSettingsApplied 表示宿主代理设置是否已注入。
	CursorSettingsApplied bool `json:"cursorSettingsApplied"`
	// NetProxySource 表示当前出站网络代理来源：system/env/direct。
	NetProxySource string `json:"netProxySource"`
	// NetProxyActive 表示当前出站网络代理是否启用。
	NetProxyActive bool `json:"netProxyActive"`
	// NetProxyUsingSystem 表示当前出站网络代理是否来自操作系统代理。
	NetProxyUsingSystem bool `json:"netProxyUsingSystem"`
	// NetProxyUsingEnv 表示当前出站网络代理是否来自环境变量。
	NetProxyUsingEnv bool `json:"netProxyUsingEnv"`
	// NetProxyHTTP 表示当前 HTTP 代理地址，已移除凭据。
	NetProxyHTTP string `json:"netProxyHttp"`
	// NetProxyHTTPS 表示当前 HTTPS 代理地址，已移除凭据。
	NetProxyHTTPS string `json:"netProxyHttps"`
	// NetProxyPACIgnored 表示检测到 PAC/自动代理但本轮按直连处理。
	NetProxyPACIgnored bool `json:"netProxyPacIgnored"`
	// NetProxyDescription 表示当前出站网络代理摘要，已移除凭据。
	NetProxyDescription string `json:"netProxyDescription"`
	// LastError 表示当前声明中的 LastError。
	LastError string `json:"lastError"`
	// CAIncomplete 表示本地 CA 材料不完整（cert/key 仅存其一），本地代理已停用。
	CAIncomplete bool `json:"caIncomplete"`
	// CAError 表示 CA 材料不完整的原始错误信息。
	CAError string `json:"caError"`
}

// StartProxy 用于处理与 StartProxy 相关的逻辑。
func (s *ProxyService) StartProxy() (ProxyState, error) {
	s.lifecycleMu.Lock()
	defer s.lifecycleMu.Unlock()
	if s.quitting.Load() {
		return s.GetState(), errors.New("助手正在退出，已取消启动")
	}
	// 启动按钮可能正好赶上后台自启动。在锁内复查，避免重复应用宿主环境。
	if state := s.GetState(); state.BackendRunning && state.ProxyRunning && state.CursorSettingsApplied {
		return state, nil
	}
	phaseStart := time.Now()
	logPhase := func(name string) {
		logger.Infof("startup phase=%s elapsed=%s", name, time.Since(phaseStart).Round(time.Millisecond))
	}

	logger.Infof("start service requested config_path=%s logs_root=%s", s.configPath, s.logsRoot)
	var rollback startupRollback
	fail := func(step string, err error) (ProxyState, error) {
		var op *net.OpError
		// Windows 的 Winsock 使用 WSAEADDRINUSE，不能按系统语言匹配报错文本。
		if errors.As(err, &op) && op.Op == "listen" && op.Addr != nil &&
			(errors.Is(err, syscall.EADDRINUSE) || runtime.GOOS == "windows" && errors.Is(err, syscall.Errno(10048))) {
			err = &listenConflict{addr: op.Addr.String(), cause: err}
		}
		err = errors.Join(err, rollback.run())
		logger.Errorf("start service failed step=%s err=%v", step, err)
		s.setLastError(err)
		s.emitState()
		return s.GetState(), err
	}
	cfg, err := s.LoadUserConfig()
	if err != nil {
		return fail("load_user_config", err)
	}
	// CA 初始化失败时本地代理不可用（MITM 停用），快速失败并引导修复。
	s.mu.RLock()
	caIncomplete := s.caIncomplete
	s.mu.RUnlock()
	if caIncomplete {
		return fail("ca_incomplete", errors.New("本地 CA 异常，本地代理不可用，请在首页执行「一键修复」后重启应用"))
	}
	if err := cursor.ValidateUserSettings(); err != nil {
		return fail("validate_cursor_settings", err)
	}
	if err := s.ensureBackendHost(); err != nil {
		return fail("ensure_backend_host", err)
	}
	logPhase("backend-host-ready")
	if !s.backendHost.IsRunning() {
		host := s.backendHost
		rollback.add("backend", host.Stop)
		logger.Infof("starting embedded backend listen_addr=%s", s.backendHost.ListenAddr())
		if err := s.backendHost.Start(); err != nil {
			return fail("start_backend", err)
		}
	} else {
		logger.Infof("embedded backend already running listen_addr=%s", s.backendHost.ListenAddr())
	}
	logPhase("backend-started")
	healthCtx, healthCancel := context.WithTimeout(context.Background(), backendReadyTimeout)
	defer healthCancel()
	if err := s.waitForBackend(healthCtx); err != nil {
		return fail("wait_backend_ready", err)
	}
	logger.Infof("embedded backend ready listen_addr=%s", s.backendHost.ListenAddr())
	logPhase("backend-ready")
	if err := s.ensureProxy(cfg); err != nil {
		return fail("ensure_proxy", err)
	}
	logPhase("proxy-ensure")

	s.mu.RLock()
	settingsWereApplied := s.cursorSettingsApplied
	s.mu.RUnlock()
	// Grok Build 的独立 Agent 与编辑器共用原生账号，不能用旧版的本地账号覆盖。
	nativeLogin := cursor.HasGrokBuildProfile() || cfg.Routing.GrokBuildProfile == "local"
	if !settingsWereApplied && !nativeLogin {
		if err := cursor.InjectCursorUserInfo(localruntime.InjectAccountEmail, localruntime.InjectAuthToken); err != nil {
			return fail("inject_cursor_user_info", err)
		}
		rollback.add("Cursor 登录态", func(context.Context) error {
			return cursor.RestoreInjectedCursorUserInfo(localruntime.InjectAuthToken)
		})
	}

	// 自动拉取 Cursor 客户端已登录的官方账号（注入前已备份到 cursor-auth-backup.json），
	// 免去用户在助手界面重复 PKCE 登录；插件市场/Skills/MCP registry 等控制面请求即可直接用。
	if !nativeLogin && s.cursorAccount != nil {
		imported, importErr := s.cursorAccount.ImportFromCursorBackup(cursor.CursorAuthBackupPath())
		if importErr != nil {
			logger.Errorf("importCursorAccountFromBackup failed: %v", importErr)
		} else if imported {
			logger.Infof("importCursorAccountFromBackup: 已自动导入 Cursor 客户端官方账号")
		}
	}

	if s.proxy != nil && !s.proxy.IsRunning() {
		proxy := s.proxy
		rollback.add("MITM 代理", proxy.Stop)
		logger.Infof("starting mitm proxy listen_addr=%s", s.proxy.Snapshot().ListenAddr)
		if err := s.proxy.Start(); err != nil {
			return fail("start_mitm_proxy", err)
		}
	}
	logPhase("mitm-started")

	logPhase("apply-cursor-settings")
	if err := s.applyCursorSettingsLocked(); err != nil {
		return fail("apply_cursor_settings", fmt.Errorf("服务已启动，但注入 Cursor 配置失败: %w", err))
	}

	s.setLastError(nil)
	s.emitState()
	state := s.GetState()
	logger.Infof(
		"start service completed backend_listen_addr=%s proxy_listen_addr=%s cursor_settings_applied=%t",
		state.BackendListenAddr,
		state.ProxyListenAddr,
		state.CursorSettingsApplied,
	)
	return state, nil
}

// StopProxy 用于处理与 StopProxy 相关的逻辑。
func (s *ProxyService) StopProxy() (ProxyState, error) {
	s.lifecycleMu.Lock()
	defer s.lifecycleMu.Unlock()

	logger.Infof("stop service requested")
	fail := func(step string, err error) (ProxyState, error) {
		logger.Errorf("stop service failed step=%s err=%v", step, err)
		s.setLastError(err)
		s.emitState()
		return s.GetState(), err
	}
	// 关闭顺序：
	// 1) 先收口 backend 活动流（TurnEnded/canceled），避免 Cursor 只看到硬断连接；
	// 2) 再停 MITM；
	// 3) 最后清理 Cursor 代理设置。
	// 原先先清代理再关 backend，会在 stop_backend 卡住时让 Cursor 立刻变成 unauthenticated。
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	var stopErr error
	if s.backendHost != nil {
		logger.Infof("stopping embedded backend listen_addr=%s", s.backendHost.ListenAddr())
		if err := s.backendHost.Stop(ctx); err != nil && !errors.Is(err, context.Canceled) {
			stopErr = errors.Join(stopErr, fmt.Errorf("stop backend: %w", err))
		}
	}
	if s.proxy != nil && s.proxy.IsRunning() {
		logger.Infof("stopping mitm proxy listen_addr=%s", s.proxy.Snapshot().ListenAddr)
		if err := s.proxy.Stop(ctx); err != nil {
			stopErr = errors.Join(stopErr, fmt.Errorf("stop mitm proxy: %w", err))
		}
	}
	if err := s.clearCursorSettingsLocked(); err != nil {
		stopErr = errors.Join(stopErr, fmt.Errorf("clear cursor settings: %w", err))
	}
	if stopErr != nil {
		return fail("stop_and_restore", stopErr)
	}

	s.setLastError(nil)
	s.emitState()
	state := s.GetState()
	logger.Infof(
		"stop service completed backend_running=%t proxy_running=%t cursor_settings_applied=%t",
		state.BackendRunning,
		state.ProxyRunning,
		state.CursorSettingsApplied,
	)
	return state, nil
}

// GetState 用于处理与 GetState 相关的逻辑。
func (s *ProxyService) GetState() ProxyState {
	var proxySnap mitm.Snapshot
	if proxy := s.currentProxy(); proxy != nil {
		proxySnap = proxy.Snapshot()
	}
	s.mu.RLock()
	lastError := s.lastError
	cursorSettingsApplied := s.cursorSettingsApplied
	caIncomplete := s.caIncomplete
	caError := s.caError
	s.mu.RUnlock()
	backendListenAddr := ""
	backendRunning := false
	if host := s.currentBackendHost(); host != nil {
		backendListenAddr = host.ListenAddr()
		backendRunning = host.IsRunning()
	}
	netProxy := netproxy.CurrentStatus()
	return ProxyState{
		ListenAddr:            proxySnap.ListenAddr,
		Running:               proxySnap.Running,
		BackendListenAddr:     backendListenAddr,
		BackendRunning:        backendRunning,
		ProxyListenAddr:       proxySnap.ListenAddr,
		ProxyRunning:          proxySnap.Running,
		GrokBuildDetected:     cursor.HasGrokBuildProfile(),
		CursorSettingsApplied: cursorSettingsApplied,
		NetProxySource:        netProxy.Source,
		NetProxyActive:        netProxy.Active,
		NetProxyUsingSystem:   netProxy.UsingSystemProxy,
		NetProxyUsingEnv:      netProxy.UsingEnvProxy,
		NetProxyHTTP:          netProxy.HTTPProxy,
		NetProxyHTTPS:         netProxy.HTTPSProxy,
		NetProxyPACIgnored:    netProxy.PACIgnored,
		NetProxyDescription:   netProxy.Description,
		LastError:             lastError,
		CAIncomplete:          caIncomplete,
		CAError:               caError,
	}
}

type listenConflict struct {
	addr  string
	cause error
}

func (e *listenConflict) Error() string {
	return fmt.Sprintf("本地监听地址 %s 已被占用。请检查系统托盘，退出重复运行的助手或释放该端口后重试。", e.addr)
}

func (e *listenConflict) Unwrap() error { return e.cause }

// ClearLastError 用于处理与 ClearLastError 相关的逻辑。
func (s *ProxyService) ClearLastError() ProxyState {
	s.setLastError(nil)
	s.emitState()
	return s.GetState()
}

// SetBaseURL 用于处理与 SetBaseURL 相关的逻辑。
func (s *ProxyService) SetBaseURL(baseURL string) (ProxyState, error) {
	_ = strings.TrimSpace(baseURL)
	err := fmt.Errorf("backend/proxy 地址已固定，不再支持直接修改 baseURL")
	s.setLastError(err)
	s.emitState()
	return s.GetState(), err
}

// setLastError 用于处理与 setLastError 相关的逻辑。
func (s *ProxyService) setLastError(err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err == nil {
		s.lastError = ""
		return
	}
	msg := strings.TrimSpace(err.Error())
	if msg == "" {
		msg = "unknown error"
	}
	s.lastError = msg
}

// emitState 用于处理与 emitState 相关的逻辑。
func (s *ProxyService) emitState() {
	app := application.Get()
	if app == nil {
		return
	}
	state := s.GetState()
	if state.Running {
		state.LastError = ""
	}
	app.Event.Emit("proxy:state", state)
}

// ShutdownForQuit 禁止新的启动请求，等当前操作收尾后只清理一次。
func (s *ProxyService) ShutdownForQuit() {
	s.quitting.Store(true)
	s.quitOnce.Do(s.shutdownForQuit)
}

func (s *ProxyService) shutdownForQuit() {
	s.lifecycleMu.Lock()
	defer s.lifecycleMu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	var finalErr error

	// 与 StopProxy 保持同一关闭顺序：先 backend 收口，再停代理，最后清设置。
	if s.backendHost != nil {
		if err := s.backendHost.Stop(ctx); err != nil && !errors.Is(err, context.Canceled) {
			finalErr = err
		}
	}
	if s.proxy != nil {
		if err := s.proxy.Stop(ctx); err != nil && !errors.Is(err, context.Canceled) {
			finalErr = errors.Join(finalErr, err)
		}
	}
	if err := s.clearCursorSettingsLocked(); err != nil {
		finalErr = errors.Join(finalErr, err)
	}
	if finalErr != nil {
		s.setLastError(finalErr)
	}
}

func (s *ProxyService) setCursorSettingsApplied(applied bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.cursorSettingsApplied = applied
}
