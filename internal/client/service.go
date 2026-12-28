package client

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	"cursor/internal/agentops"
	"cursor/internal/appdata"
	backend "cursor/internal/backend"
	"cursor/internal/backend/forwarder"
	serverconfig "cursor/internal/backend/server/config"
	"cursor/internal/certs"
	"cursor/internal/configprofile"
	"cursor/internal/cursoraccount"
	"cursor/internal/historymetrics"
	"cursor/internal/logger"
	"cursor/internal/mitm"
	"cursor/internal/netproxy"
	"cursor/internal/requestlab"
	"cursor/internal/routing"
)

const (
	// publicAPITimeout 表示当前模块中的 publicAPITimeout 状态值。
	publicAPITimeout = 15 * time.Second
	// backendReadyTimeout 表示等待嵌入式 backend 就绪的最长时间。
	backendReadyTimeout = 15 * time.Second
	// backendHealthCheckInterval 表示轮询 backend 健康检查的间隔。
	backendHealthCheckInterval = 1 * time.Second
	// backendHealthCheckAttemptTimeout 限制单次健康检查耗时，避免一次阻塞吃掉全部启动预算。
	backendHealthCheckAttemptTimeout = 1 * time.Second
)

// ProxyService 定义了当前模块中的 ProxyService 类型。
type ProxyService struct {
	// proxy 表示当前声明中的 proxy。
	proxy *mitm.ProxyServer
	// certManager 用于在代理监听地址变化时重建 MITM 服务。
	certManager *certs.Manager
	// backendHost 表示当前嵌入式 backend 服务。
	backendHost *backend.Host
	// cursorAccount 持有仅供插件、Skills 和 MCP 控制面使用的真实 Cursor 身份。
	cursorAccount  *cursoraccount.Manager
	requestLab     *requestlab.Lab
	routingHist    *routing.History
	routingMetrics *routing.MetricsSnapshot
	agentOps       *agentops.Console
	profiles       *configprofile.Store

	// lifecycleMu serializes start/stop transitions so a Cursor launch cannot
	// observe a partially started proxy while the automatic startup is running.
	lifecycleMu sync.Mutex
	// 退出是终态，排队中的自动启动不能在宿主设置还原后重新接管。
	quitting atomic.Bool
	quitOnce sync.Once

	// mu 表示当前声明中的 mu。
	mu sync.RWMutex
	// lastError 表示当前声明中的 lastError。
	lastError string
	// cursorSettingsApplied 表示当前是否已完成宿主代理设置注入。
	cursorSettingsApplied bool
	// caIncomplete 表示本地 CA 材料不完整（cert/key 仅存其一），本地代理已降级停用。
	caIncomplete bool
	// caError 表示 CA 材料不完整的原始错误信息。
	caError string

	// configMu 表示当前声明中的 configMu。
	configMu sync.Mutex
	// configPath 表示当前声明中的 configPath。
	configPath string
	// store 表示统一的配置存储。
	store *serverconfig.Store
	// configs 提供热加载配置（含镜像记录开关）。
	configs *serverconfig.Manager
	// caCertPEM 表示当前声明中的 caCertPEM。
	caCertPEM []byte

	// caFileMu 表示当前声明中的 caFileMu。
	caFileMu sync.Mutex
	// caFilePath 表示当前声明中的 caFilePath。
	caFilePath string

	// publicClient 表示当前声明中的 publicClient。
	publicClient *http.Client
	// logsRoot 表示当前声明中的 logsRoot。
	logsRoot string
	// modelTestMu 保护模型测速缓存。
	modelTestMu sync.RWMutex
	// modelTestResults 保存当前进程内的模型测速结果。
	modelTestResults map[string]ModelAdapterTestResult
	// modelTestResultsSaveMu 串行化测速结果落盘（固定 .tmp 文件名并发竞争防护，
	// 参照 cursoraccount 的 saveMu）：两个落盘 goroutine 交错写同一 tmp 时，
	// rename 失败回退分支还会误删刚持久化的文件。
	modelTestResultsSaveMu sync.Mutex

	// modelCatalogCache 缓存模型列表结果，减少重复网络调用。
	modelCatalogCache *metadataCache[ModelCatalogResult]
	// providerBalanceCache 缓存余额查询成功结果，减少重复网络调用。
	providerBalanceCache *metadataCache[ProviderBalance]
	// providerBalanceNegativeCache 负缓存「确定性不支持/失败」的余额查询结果，
	// 避免上游不支持计费接口时每轮轮询都全策略链重打上游。
	providerBalanceNegativeCache *metadataCache[ProviderBalance]

	// syncProviderBalancesMu 串行化账号变更后的余额同步，多入口并发触发时合并执行。
	syncProviderBalancesMu sync.Mutex
	// syncGeneration 是余额同步的代际号：每完成一轮全量刷新自增一次。
	// 并发触发方在获锁前快照该值，获锁后发现代际已前进即说明排队期间
	// 已有更新一轮同步完成，可直接返回，避免 N 个入口各自重复全量刷新。
	syncGeneration      uint64
	loginSyncMu         sync.Mutex
	syncedLoginSessions map[string]struct{}
}

// MarkCAIncomplete 记录 CA 材料不完整状态（应用降级启动时由 runner 调用）。
// 本地代理因此停用，前端据此展示「一键修复」入口。
func (s *ProxyService) MarkCAIncomplete(err error) {
	if s == nil {
		return
	}
	s.mu.Lock()
	s.caIncomplete = true
	s.caError = ""
	if err != nil {
		s.caError = err.Error()
	}
	s.mu.Unlock()
}

// ClearCAIncomplete 清除 CA 材料不完整状态（修复成功后调用），使 StartProxy 的
// caIncomplete 硬门放行。调用方应先确保 certManager/caCertPEM 已更新为有效 CA。
func (s *ProxyService) ClearCAIncomplete() {
	if s == nil {
		return
	}
	s.mu.Lock()
	s.caIncomplete = false
	s.caError = ""
	s.mu.Unlock()
}

// reloadCAFromDiskLocked 修复并重新加载本地 CA，同时重建停止的代理，避免继续使用旧签名器。
// 调用方须依次持有 lifecycleMu、caFileMu、mu；运行中的代理必须先停止，且拒绝时不改磁盘。
// 返回的 backupPath 为残留文件备份路径（空表示材料原本就完整、未重建）。
func (s *ProxyService) reloadCAFromDiskLocked() (backupPath string, err error) {
	if s == nil {
		return "", errors.New("proxy service is not initialized")
	}
	var proxySnapshot mitm.Snapshot
	if s.proxy != nil {
		proxySnapshot = s.proxy.Snapshot()
		if proxySnapshot.Running {
			return "", errors.New("代理正在运行，请先停止服务后再修复或重载 CA")
		}
	}
	certPath := appdata.CACertFilePath()
	keyPath := appdata.CAKeyFilePath()
	manager, backup, err := certs.RepairAndReloadManager(certPath, keyPath)
	if err != nil {
		return backup, err
	}
	if manager == nil {
		return backup, errors.New("CA reload returned nil manager")
	}
	// ProxyServer 构造时捕获 CA 和证书缓存；仅替换 certManager 不会更新它们。
	// 先构造替代实例，成功后再一起发布，避免前端看见新 CA 而代理仍用旧 CA。
	var replacement *mitm.ProxyServer
	if s.proxy != nil {
		replacement, err = mitm.NewProxyServer(proxySnapshot.ListenAddr, proxySnapshot.BaseURL, appdata.HistoryRootPath(), s.configs, manager)
		if err != nil {
			return backup, fmt.Errorf("rebuild proxy after CA reload: %w", err)
		}
	}
	s.certManager = manager
	s.proxy = replacement
	newPEM := manager.CACertPEM()
	copiedCert := make([]byte, len(newPEM))
	copy(copiedCert, newPEM)
	s.caCertPEM = copiedCert
	s.caFilePath = certPath
	s.caIncomplete = false
	s.caError = ""
	return backup, nil
}

// ReloadCAFromDisk 是 reloadCAFromDiskLocked 的公开入口（供 bridge 调用）。
// 与 StartProxy/StopProxy 串行；运行中拒绝修复，停止后重建代理，再 emitState 同步前端。
// 返回 backupPath（空表示材料已完整、未重建）。
func (s *ProxyService) ReloadCAFromDisk() (backupPath string, err error) {
	if s == nil {
		return "", errors.New("proxy service is not initialized")
	}
	s.lifecycleMu.Lock()
	defer s.lifecycleMu.Unlock()
	// 与 ApplyCursorSettings 的文件写入保持相同顺序：caFileMu -> mu。
	s.caFileMu.Lock()
	s.mu.Lock()
	backup, err := s.reloadCAFromDiskLocked()
	s.mu.Unlock()
	s.caFileMu.Unlock()
	if err != nil {
		s.setLastError(err)
		s.emitState()
		return backup, err
	}
	s.setLastError(nil)
	s.emitState()
	return backup, nil
}

// CertManagerRepairedAt 暴露当前 certManager 的 RepairedAt（供 bridge 在热重载后刷新）。
func (s *ProxyService) CertManagerRepairedAt() time.Time {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.certManager == nil {
		return time.Time{}
	}
	return s.certManager.RepairedAt
}

// NewProxyService 用于处理与 NewProxyService 相关的逻辑。
func NewProxyService(proxy *mitm.ProxyServer, certManager *certs.Manager, caCertPEM []byte) *ProxyService {
	if err := appdata.EnsureAssistantHome(); err != nil {
		logger.Errorf("ensure assistant home failed: %v", err)
	}
	copiedCert := make([]byte, len(caCertPEM))
	copy(copiedCert, caCertPEM)

	service := &ProxyService{
		proxy:            proxy,
		certManager:      certManager,
		configPath:       resolveUserConfigPath(),
		logsRoot:         resolveLogsRootPath(),
		caCertPEM:        copiedCert,
		publicClient:     netproxy.NewHTTPClient(publicAPITimeout),
		modelTestResults: make(map[string]ModelAdapterTestResult),

		modelCatalogCache:            newMetadataCache[ModelCatalogResult](modelCatalogCacheTTL),
		providerBalanceCache:         newMetadataCache[ProviderBalance](providerBalanceCacheTTL),
		providerBalanceNegativeCache: newMetadataCache[ProviderBalance](providerBalanceNegativeCacheTTL),
	}
	service.cursorAccount = cursoraccount.NewManager(
		appdata.DataRootPath(),
		filepath.Join(appdata.DataRootPath(), "cursor-account.json"),
		netproxy.NewHTTPClient(publicAPITimeout),
	)
	service.requestLab = requestlab.New(
		appdata.HistoryRootPath(),
		filepath.Join(appdata.DataRootPath(), "request-lab", "exports"),
	)
	service.routingHist = &routing.History{}
	service.routingMetrics = routing.NewMetricsSnapshot()
	service.profiles = configprofile.New(filepath.Join(appdata.DataRootPath(), "profiles"))
	service.agentOps = agentops.New(
		filepath.Join(appdata.DataRootPath(), "agent-ops", "exports"),
		func() []forwarder.DelegationTaskSnapshot {
			if host := service.currentBackendHost(); host == nil {
				return nil
			} else {
				return host.DelegationTaskSnapshots()
			}
		},
		func(id string) bool {
			if host := service.currentBackendHost(); host == nil {
				return false
			} else {
				return host.CancelDelegationTask(id)
			}
		},
	)
	service.loadPersistedModelAdapterTestResults()
	service.store = serverconfig.NewStore(service.configPath, service.logsRoot)
	if m, err := serverconfig.NewManager(context.Background(), service.store); err == nil {
		service.configs = m
		m.SetRoutingMetricsSnapshot(service.routingMetrics)
	} else {
		// 配置管理器初始化失败不影响启动：镜像开关关闭（镜像记录不启用），回落语义不变。
		logger.Warnf("init mirror capture config manager failed: %v", err)
	}
	host, err := backend.NewHost(service.store, service.cursorAccount)
	if err != nil {
		logger.Errorf("init backend host failed: %v", err)
	} else {
		service.backendHost = host
		host.SetRoutingMetricsSnapshot(service.routingMetrics)
	}
	return service
}

func (s *ProxyService) wireRoutingMetricsSnapshot() {
	if s == nil || s.routingMetrics == nil {
		return
	}
	if s.backendHost != nil {
		s.backendHost.SetRoutingMetricsSnapshot(s.routingMetrics)
	}
	if s.configs != nil {
		s.configs.SetRoutingMetricsSnapshot(s.routingMetrics)
	}
}

// currentBackendHost 返回 backend host 的持锁快照（可能为 nil）。
// 写侧 ensureBackendHost 在 lifecycleMu 下执行，但 bridge RPC 读方不持
// lifecycleMu：无锁读是数据竞争（[]byte/指针撕裂、新旧混合状态），统一经 s.mu 同步。
func (s *ProxyService) currentBackendHost() *backend.Host {
	if s == nil {
		return nil
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.backendHost
}

// currentProxy 返回 mitm 代理的持锁快照（可能为 nil），读写均经 s.mu 同步
// （写侧 ensureProxy 原先只在 lifecycleMu 下写，GetState/ApplyCursorSettings
// 等读方不持该锁）。
func (s *ProxyService) currentProxy() *mitm.ProxyServer {
	if s == nil {
		return nil
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.proxy
}

// currentCertManager 返回 CA 管理器的持锁快照（可能为 nil）。
// 写侧 reloadCAFromDiskLocked 持 s.mu 重写，读方必须同锁。
func (s *ProxyService) currentCertManager() *certs.Manager {
	if s == nil {
		return nil
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.certManager
}

func (s *ProxyService) ensureBackendHost() error {
	if s == nil {
		return nil
	}
	s.mu.RLock()
	existing := s.backendHost
	s.mu.RUnlock()
	if existing != nil {
		return nil
	}
	host, err := backend.NewHost(s.store, s.cursorAccount)
	if err != nil {
		return err
	}
	s.mu.Lock()
	if s.backendHost == nil {
		s.backendHost = host
	} else {
		host = s.backendHost // 并发兜底：保留先创建的实例，丢弃本次结果
	}
	s.mu.Unlock()
	s.wireRoutingMetricsSnapshot()
	return nil
}

// HasActiveConversation reports whether an embedded backend stream is still processing a conversation.
func (s *ProxyService) HasActiveConversation(conversationID, requestID string) bool {
	host := s.currentBackendHost()
	if s == nil || host == nil {
		return false
	}
	return host.HasActiveConversation(conversationID, requestID)
}

// GetRecentWorkspaceRoot returns the latest workspace seen by the embedded backend.
func (s *ProxyService) GetRecentWorkspaceRoot() string {
	host := s.currentBackendHost()
	if s == nil || host == nil {
		return ""
	}
	return host.GetRecentWorkspaceRoot()
}

func (s *ProxyService) ClearProviderSpend(scope historymetrics.ProviderSpendScope) error {
	return s.currentBackendHost().ClearProviderSpend(scope)
}

// ResetUsageMetrics 清空当前 backend writer 管理的用量统计。
func (s *ProxyService) ResetUsageMetrics() error {
	host := s.currentBackendHost()
	if s == nil || host == nil {
		return historymetrics.ResetUsageFile(appdata.UsageFilePath())
	}
	return host.ResetUsageMetrics()
}

func (s *ProxyService) ensureProxy(cfg serverconfig.Config) error {
	if s == nil {
		return nil
	}
	baseURL := ""
	if host := s.currentBackendHost(); host != nil {
		baseURL = host.BaseURL()
	}
	if baseURL == "" {
		baseURL = "http://" + cfg.BackendListenAddr
	}
	listenAddr := cfg.ProxyListenAddr

	if proxy := s.currentProxy(); proxy != nil {
		snapshot := proxy.Snapshot()
		if snapshot.ListenAddr == listenAddr {
			return proxy.UpdateBaseURL(baseURL)
		}
		if snapshot.Running {
			return fmt.Errorf("代理正在运行，不能从 %s 切换到 %s，请先停止服务", snapshot.ListenAddr, listenAddr)
		}
	}

	proxyServer, err := mitm.NewProxyServer(listenAddr, baseURL, appdata.HistoryRootPath(), s.configs, s.currentCertManager())
	if err != nil {
		return err
	}
	s.mu.Lock()
	s.proxy = proxyServer
	s.mu.Unlock()
	return nil
}

func (s *ProxyService) waitForBackend(ctx context.Context) error {
	host := s.currentBackendHost()
	if s == nil || host == nil {
		return nil
	}
	ticker := time.NewTicker(backendHealthCheckInterval)
	defer ticker.Stop()
	var lastErr error
	for {
		healthCtx, healthCancel := context.WithTimeout(ctx, backendHealthCheckAttemptTimeout)
		err := host.HealthCheck(healthCtx)
		healthCancel()
		if err == nil {
			return nil
		}
		lastErr = err
		select {
		case <-ctx.Done():
			if lastErr != nil {
				return fmt.Errorf("等待内置后端就绪失败: %w", lastErr)
			}
			return ctx.Err()
		case <-ticker.C:
		}
	}
}
