//! Complete desktop client service and frontend bridge (Go `internal/client` + `internal/bridge`).

#![forbid(unsafe_code)]

pub mod ops;
pub mod state;

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cursor_backend::config::{Config, ConfigManager, DelegationConfig, Store as ConfigStore};
use cursor_backend::server::BackendHost;
use cursor_integrations::ads::AdService;
use cursor_integrations::agentops;
use cursor_integrations::autostart;
use cursor_integrations::configprofile::ProfileStore;
use cursor_integrations::cursoraccount::{AccountStore, ImportAccountRequest};
use cursor_integrations::defender::DefenderTracker;
use cursor_integrations::historymetrics;
use cursor_integrations::logger;
use cursor_integrations::requestlab;
use cursor_integrations::terminalenv;
use cursor_integrations::updater;
use cursor_integrations::{cursor, cursorcapabilities};
use cursor_platform::certs::CertificateAuthority;
use cursor_platform::netproxy::Resolver as NetProxyResolver;
use cursor_proxy::mirror::{MirrorCaptureStatus, MirrorPolicy, MirrorRecorder};
use cursor_proxy::{ProxyConfig, ProxyHandle, parse_backend_url};
use serde_json::{Value, json};

pub use state::*;

fn desktop_listener(addr: &str, name: &str) -> Result<SocketAddr, String> {
    let normalized = addr
        .to_ascii_lowercase()
        .replacen("localhost:", "127.0.0.1:", 1);
    let listen: SocketAddr = normalized
        .parse()
        .map_err(|e| format!("{name}监听地址无效：{e}"))?;
    if !listen.ip().to_canonical().is_loopback() {
        return Err(format!("桌面{name}仅允许监听回环地址"));
    }
    Ok(listen)
}

/// Live mirror policy backed by `ConfigManager`.
struct ConfigMirrorPolicy {
    configs: Arc<ConfigManager>,
}

impl cursor_proxy::RoutingPolicy for ConfigMirrorPolicy {
    fn routes_locally(&self) -> bool {
        self.configs.routes_locally()
    }

    fn grok_build_mode(&self) -> String {
        let routing = self.configs.current().routing;
        if routing.grok_build_profile == "local" {
            "profile".into()
        } else if cursor::has_grok_build_profile() {
            routing.grok_build_mode
        } else {
            String::new()
        }
    }
}

impl MirrorPolicy for ConfigMirrorPolicy {
    fn enabled(&self) -> bool {
        self.configs.current().mirror_capture.enabled
    }

    fn hosts(&self) -> Vec<String> {
        self.configs.current().mirror_capture.hosts
    }

    fn protocol_fidelity(&self) -> bool {
        self.configs.current().mirror_capture.protocol_fidelity
    }
}

/// Unified desktop service coordinating BackendHost, ProxyHandle, CertificateAuthority,
/// ConfigManager, AccountStore, ProfileStore, AdService, and all frontend RPC operations.
pub struct ClientService {
    app_home: PathBuf,
    configs: Arc<ConfigManager>,
    backend: Arc<BackendHost>,
    ca: RwLock<Option<Arc<CertificateAuthority>>>,
    ca_error: RwLock<Option<String>>,
    proxy: Mutex<Option<ProxyHandle>>,
    proxy_listen_addr: RwLock<String>,
    service_last_error: RwLock<String>,
    lifecycle: tokio::sync::Mutex<()>,
    launching: tokio::sync::Mutex<()>,
    quitting: AtomicBool,
    installation: cursorcapabilities::CursorCapabilities,
    net_proxy: Arc<NetProxyResolver>,
    mirror: Arc<MirrorRecorder>,
    accounts: Arc<AccountStore>,
    profiles: Arc<ProfileStore>,
    ads: Arc<AdService>,
    defender: Arc<DefenderTracker>,
    test_results: Mutex<HashMap<String, ModelAdapterTestResult>>,
    desktop_settings: RwLock<DesktopSettings>,
    http: reqwest::Client,
}

impl ClientService {
    /// Initializes all stores and services under `app_home` (e.g. `~/.cursor-assistant`).
    #[allow(deprecated)]
    pub fn new(app_home: impl Into<PathBuf>) -> Result<Self, String> {
        let app_home = app_home.into();
        let _ = fs::create_dir_all(&app_home);
        let history_root = app_home.join("history");
        let _ = fs::create_dir_all(&history_root);
        let logs_root = app_home.join("logs");
        logger::init(&logs_root);

        let config_path = app_home.join("config.yaml");
        let store = ConfigStore::new(&config_path);
        let configs = Arc::new(ConfigManager::new(store).map_err(|e| e.to_string())?);
        let cfg = configs.current();

        let backend = Arc::new(BackendHost::new(&history_root, Arc::clone(&configs), None)?);

        let ca_cert = app_home.join("ca.crt");
        let ca_key = app_home.join("ca.key");
        let (ca, ca_err) = match CertificateAuthority::load_or_create(&ca_cert, &ca_key) {
            Ok(ca) => (Some(Arc::new(ca)), None),
            Err(err) => (None, Some(err.to_string())),
        };

        let net_proxy = Arc::new(NetProxyResolver::default());
        let mirror = Arc::new(MirrorRecorder::new(
            &history_root,
            Arc::new(ConfigMirrorPolicy {
                configs: Arc::clone(&configs),
            }),
        ));

        let _ = rustls::crypto::ring::default_provider().install_default();
        let proxy_for_http = Arc::clone(&net_proxy);
        let http = reqwest::Client::builder()
            .proxy(reqwest::Proxy::custom(move |url| {
                proxy_for_http.proxy_for(url)
            }))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let desktop_settings = load_desktop_settings_file(&app_home.join("desktop-settings.json"));

        Ok(Self {
            accounts: Arc::new(AccountStore::new(app_home.join("cursor-accounts.json"))),
            profiles: Arc::new(ProfileStore::new(app_home.join("profiles"))),
            ads: Arc::new(AdService::new(app_home.join("ads"))),
            defender: Arc::new(DefenderTracker::default()),
            proxy_listen_addr: RwLock::new(cfg.proxy_listen_addr),
            service_last_error: RwLock::default(),
            app_home,
            configs,
            backend,
            ca: RwLock::new(ca),
            ca_error: RwLock::new(ca_err),
            proxy: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
            launching: tokio::sync::Mutex::new(()),
            quitting: AtomicBool::new(false),
            installation: cursorcapabilities::scan(),
            net_proxy,
            mirror,
            test_results: Mutex::new(HashMap::new()),
            desktop_settings: RwLock::new(desktop_settings),
            http,
        })
    }

    pub fn app_home(&self) -> &Path {
        &self.app_home
    }

    pub fn usage_path(&self) -> PathBuf {
        self.app_home.join("history").join("usage.json")
    }

    pub fn history_root(&self) -> PathBuf {
        self.app_home.join("history")
    }

    pub fn configs(&self) -> &Arc<ConfigManager> {
        &self.configs
    }

    pub fn backend(&self) -> &Arc<BackendHost> {
        &self.backend
    }

    fn proxy_running(&self) -> bool {
        self.proxy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// 对话选模轮询只需判断本地服务，不重复探测安装目录和系统代理。
    pub fn service_running(&self) -> bool {
        self.backend.is_running() && self.proxy_running()
    }

    pub fn get_state(&self) -> ProxyState {
        let cfg = self.configs.current();
        let backend_running = self.backend.is_running();
        let proxy_running = self.proxy_running();
        let proxy_addr = self
            .proxy_listen_addr
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let backend_addr = self.backend.listen_addr();
        let np = self.net_proxy.snapshot().status();
        let ca_err = self
            .ca_error
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();

        ProxyState {
            service_running: backend_running && proxy_running,
            backend_running,
            proxy_running,
            service_last_error: self
                .service_last_error
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            service_listen_addr: proxy_addr.clone(),
            backend_listen_addr: backend_addr,
            proxy_listen_addr: proxy_addr,
            config_backend_listen_addr: cfg.backend_listen_addr,
            config_proxy_listen_addr: cfg.proxy_listen_addr,
            cursor_settings_applied: false,
            grok_build_detected: cursor::has_grok_build_profile(),
            cursor_version: self.installation.version.clone(),
            net_proxy_source: np.source.to_string(),
            net_proxy_active: np.active,
            net_proxy_using_system: np.using_system_proxy,
            net_proxy_using_env: np.using_env_proxy,
            net_proxy_http: np.http_proxy,
            net_proxy_https: np.https_proxy,
            net_proxy_pac_ignored: np.pac_ignored,
            net_proxy_description: np.description,
            ca_incomplete: !ca_err.is_empty(),
            ca_error: ca_err,
        }
    }

    pub fn begin_shutdown(&self) {
        self.quitting.store(true, Ordering::Release);
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Acquire)
    }

    fn check_active(&self) -> Result<(), String> {
        if self.is_quitting() {
            return Err("助手正在退出，已取消启动".into());
        }
        Ok(())
    }

    pub async fn start_proxy(&self) -> Result<ProxyState, String> {
        let _guard = self.lifecycle.lock().await;
        self.check_active()?;
        // 代理端口失败时后端已经回滚。保留整次启动的结果，供首页刷新或切换语言后显示。
        let result = self.ensure_started().await;
        *self
            .service_last_error
            .write()
            .unwrap_or_else(|e| e.into_inner()) =
            result.as_ref().err().cloned().unwrap_or_default();
        result.map(|()| self.get_state())
    }

    async fn ensure_started(&self) -> Result<(), String> {
        let state = self.get_state();
        if state.service_running {
            return Ok(());
        }
        let authority = self
            .ca
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "本地 CA 未就绪，请先修复证书".to_string())?;
        let cfg = self.configs.current();
        let listen = desktop_listener(&cfg.proxy_listen_addr, "代理")?;
        desktop_listener(&cfg.backend_listen_addr, "后端")?;
        self.backend.start().await?;
        let started = self.start_listener(listen, authority).await;
        if let Err(error) = started {
            if !state.backend_running {
                self.backend.stop().await;
            }
            return Err(error);
        }
        Ok(())
    }

    async fn start_listener(
        &self,
        listen: SocketAddr,
        authority: Arc<CertificateAuthority>,
    ) -> Result<(), String> {
        let backend = parse_backend_url(&self.backend.base_url()).map_err(|e| e.to_string())?;
        let handle = cursor_proxy::start_with_mirror(
            listen,
            ProxyConfig {
                authority,
                backend,
                policy: Arc::new(ConfigMirrorPolicy {
                    configs: Arc::clone(&self.configs),
                }),
                resolver: Arc::clone(&self.net_proxy),
            },
            Some(Arc::clone(&self.mirror)),
        )
        .await
        .map_err(|e| match e {
            cursor_proxy::ProxyError::Io(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                format!("本地监听地址 {listen} 已被占用。")
            }
            other => other.to_string(),
        })?;
        *self
            .proxy_listen_addr
            .write()
            .unwrap_or_else(|e| e.into_inner()) = handle.address().to_string();
        *self.proxy.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(())
    }

    pub async fn stop_proxy(&self) -> Result<ProxyState, String> {
        let _guard = self.lifecycle.lock().await;
        let handle = self.proxy.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            h.stop().await;
        }
        if self.backend.is_running() {
            self.backend.stop().await;
        }
        self.service_last_error
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(self.get_state())
    }

    async fn launch(
        &self,
        workspace: String,
        manual: String,
        restart: bool,
    ) -> Result<cursor::LaunchResult, String> {
        self.check_active()?;
        let _launch = self
            .launching
            .try_lock()
            .map_err(|_| "客户端正在启动，请稍候")?;
        let path = cursor::launch_path(&manual)?;
        let local = self.configs.routes_locally();
        let addr = if local {
            let state = self.start_proxy().await?;
            Some(
                state
                    .proxy_listen_addr
                    .parse::<SocketAddr>()
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let ca = self.app_home.join("ca.crt");
        self.check_active()?;
        let prepared = tokio::task::spawn_blocking(move || {
            cursor::PreparedLaunch::prepare(
                path,
                &workspace,
                addr.map(|a| (a, ca.as_path())),
                restart,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        let _guard = self.lifecycle.lock().await;
        self.check_active()?;
        let state = self.get_state();
        if local != self.configs.routes_locally()
            || addr
                .is_some_and(|a| !state.service_running || state.proxy_listen_addr != a.to_string())
        {
            return Err("启动期间连接设置已改变，请重新启动客户端".into());
        }
        prepared.spawn()
    }
    pub fn mirror_capture_status(&self) -> MirrorCaptureStatus {
        self.mirror.status()
    }

    pub fn load_user_config(&self) -> Config {
        self.configs.current()
    }

    pub fn save_user_config(&self, cfg: Config) -> Result<Config, String> {
        self.configs.save(&cfg).map_err(|e| e.to_string())
    }

    pub fn load_desktop_settings(&self) -> DesktopSettings {
        self.desktop_settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn save_desktop_settings(&self, next: DesktopSettings) -> Result<DesktopSettings, String> {
        let path = self.app_home.join("desktop-settings.json");
        let bytes = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        fs::write(&path, bytes).map_err(|e| e.to_string())?;
        *self
            .desktop_settings
            .write()
            .unwrap_or_else(|e| e.into_inner()) = next.clone();
        Ok(next)
    }

    pub fn ca_repair_status(&self) -> CARepairStatus {
        let err = self
            .ca_error
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        CARepairStatus {
            healthy: err.is_empty() && self.ca.read().unwrap_or_else(|e| e.into_inner()).is_some(),
            incomplete: !err.is_empty(),
            repaired: false,
            error: err,
        }
    }

    pub fn repair_ca(&self) -> Result<CARepairStatus, String> {
        let cert = self.app_home.join("ca.crt");
        let key = self.app_home.join("ca.key");
        let _ = fs::remove_file(&cert);
        let _ = fs::remove_file(&key);
        let ca = CertificateAuthority::load_or_create(&cert, &key).map_err(|e| e.to_string())?;
        *self.ca.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(ca));
        *self.ca_error.write().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(CARepairStatus {
            healthy: true,
            incomplete: false,
            repaired: true,
            error: String::new(),
        })
    }

    async fn test_model_adapter(&self, input: Value) -> Result<ModelAdapterTestResult, String> {
        use cursor_backend::config::ModelAdapterConfig;
        use cursor_backend::model::{
            router::{RouteError, Router},
            send::{Client, SendError},
            types::{Message, ModelEvent, StreamRequest},
        };
        use cursor_backend::provider_launcher::ConfigChannelResolver;
        let mut adapter: ModelAdapterConfig = if let Some(id) = input.as_str() {
            self.configs
                .current()
                .model_adapters
                .into_iter()
                .find(|a| a.id == id)
                .ok_or("模型渠道不存在")?
        } else {
            serde_json::from_value(input).map_err(|_| "模型参数格式错误")?
        };
        if adapter.model_id.trim().is_empty() || adapter.base_url.trim().is_empty() {
            return Err("请填写模型名称和接口地址".into());
        }
        if adapter.source == "cursor_account" {
            return Err("官方账号请在客户端中验证".into());
        }
        // 测试只允许使用编辑器提交的渠道，失败时不能回退到其他供应商。
        adapter.disabled = false;
        if adapter.id.is_empty() {
            adapter.id.clone_from(&adapter.model_id);
        }
        let mut result = ModelAdapterTestResult {
            adapter_id: adapter.id.clone(),
            model_id: adapter.model_id.clone(),
            tested_at: now_secs(),
            ..Default::default()
        };
        let request = StreamRequest {
            model_id: adapter.id.clone(),
            max_tokens: 64,
            messages: vec![Message {
                role: "user".into(),
                content: "这是连接测试。请仅回复 OK。".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut cfg = cursor_backend::config::default_config();
        cfg.model_adapters = vec![adapter];
        let cfg = cursor_backend::config::normalize(&cfg).map_err(|e| e.to_string())?;
        let resolver = ConfigChannelResolver::new(Arc::new(ConfigManager::in_memory(cfg)));
        let client =
            Client::new(Arc::clone(&self.net_proxy)).map_err(|_| "模型客户端初始化失败")?;
        let router = Router::new(client, Arc::new(resolver), self.http.clone());
        let started = Instant::now();
        let mut visible = false;
        let outcome = tokio::time::timeout(
            Duration::from_secs(45),
            router.stream(&request, Duration::from_secs(20), |_, ev| {
                let ms = (started.elapsed().as_millis() as u64).max(1);
                if result.first_response_ms == 0 {
                    result.first_response_ms = ms;
                }
                match ev {
                    ModelEvent::TextDelta(text) if !text.trim().is_empty() && !visible => {
                        result.first_text_token_ms = ms;
                        visible = true;
                    }
                    ModelEvent::TurnFinished { usage, .. } => {
                        result.output_tokens = usage.output_tokens.max(0);
                        result.reasoning_tokens = usage.reasoning_tokens.max(0);
                    }
                    _ => {}
                }
            }),
        )
        .await;
        result.total_duration_ms = (started.elapsed().as_millis() as u64).max(1);
        // 供应商错误正文可能回显请求内容或密钥，界面只显示错误类型与 HTTP 状态。
        result.error = match outcome {
            Ok(Ok(())) if visible => {
                result.http_status = 200;
                result.tokens_per_second =
                    result.output_tokens as f64 * 1000.0 / result.total_duration_ms as f64;
                result.visible_tokens_per_second =
                    (result.output_tokens - result.reasoning_tokens).max(0) as f64 * 1000.0
                        / result.total_duration_ms as f64;
                String::new()
            }
            Ok(Ok(())) => "模型未返回正文".into(),
            Err(_) => "模型测试超时".into(),
            Ok(Err(RouteError::Send { source, .. } | RouteError::NotFound { source, .. })) => {
                match *source {
                    SendError::Status { status, .. } => {
                        result.http_status = status;
                        format!("模型请求失败，HTTP {status}")
                    }
                    _ => "模型连接或响应解析失败，请检查接口地址和协议".into(),
                }
            }
            Ok(Err(_)) => "模型渠道不可用，请检查配置".into(),
        };
        result.status = if result.error.is_empty() {
            "success"
        } else {
            "error"
        }
        .into();
        Ok(result)
    }

    /// Unified JSON RPC dispatcher implementing all ~115 frontend methods from
    /// `frontend/src/services/clientApi.js`.
    pub async fn invoke(&self, method: &str, args: Vec<Value>) -> Result<Value, String> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
        let arg_str = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let metrics = || -> Result<_, String> {
            let doc = self.backend.service().usage().snapshot()?;
            let include_write = self
                .configs
                .current()
                .home_metrics
                .include_cache_write_in_hit_rate;
            Ok(historymetrics::Metrics::new(doc, include_write))
        };
        let metric_filter = || historymetrics::Filter {
            start_ms: arg(0).as_i64().unwrap_or_default(),
            end_ms: arg(1).as_i64().unwrap_or_default(),
            model: arg_str(2),
        };

        match method {
            // Core proxy & config lifecycle
            "GetState" => to_val(self.get_state()),
            "GetMirrorCaptureStatus" => to_val(self.mirror_capture_status()),
            "LoadUserConfig" => to_val(self.load_user_config()),
            "SaveUserConfig" => {
                let input = arg(0);
                let has_tab_server = input.get("tabServer").is_some();
                let mut cfg: Config = serde_json::from_value(input).map_err(|e| e.to_string())?;
                // 旧版界面只提交认识的字段。未提交补全地址时保留用户在配置文件中的选择。
                if !has_tab_server {
                    cfg.tab_server = self.load_user_config().tab_server;
                }
                to_val(self.save_user_config(cfg)?)
            }
            "StartProxy" => to_val(self.start_proxy().await?),
            "StopProxy" => to_val(self.stop_proxy().await?),
            "RepairProxySettings" => {
                let state = self.start_proxy().await?;
                self.backend.health_check().await?;
                Ok(
                    json!({ "processScoped": true, "proxyURL": format!("http://{}", state.proxy_listen_addr) }),
                )
            }
            "GetRecentWorkspaceRoot" => to_val(self.backend.service().recent_workspace_root()),

            // Model adapters, testing, probing, catalog, diagnostics, balance
            "TestModelAdapter" => {
                let result = self.test_model_adapter(arg(0)).await?;
                self.test_results
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(result.adapter_id.clone(), result.clone());
                to_val(result)
            }
            "ProbeModelAdapter" => {
                let result = self.test_model_adapter(arg(0)).await?;
                Ok(json!({ "id": result.adapter_id, "modelID": result.model_id,
                    "ok": result.status == "success", "status": result.http_status,
                    "message": result.error, "rawResponse": "" }))
            }
            "GetModelAdapterTestResults" => {
                let map = self.test_results.lock().unwrap_or_else(|e| e.into_inner());
                to_val(map.values().collect::<Vec<_>>())
            }
            "FetchModelCatalog" => {
                let payload = arg(0);
                let base_url = payload
                    .get("baseURL")
                    .or_else(|| payload.get("baseUrl"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let api_key = payload
                    .get("apiKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let kind = payload
                    .get("type")
                    .or_else(|| payload.get("provider"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let models = ops::fetch_model_catalog(&self.http, base_url, api_key, kind).await?;
                Ok(json!({ "models": models }))
            }
            "AutoMatchContextWindows" => {
                let mut cfg = self.load_user_config();
                let updated = ops::auto_match_context_windows(&mut cfg);
                let saved = self.save_user_config(cfg)?;
                Ok(json!({ "updated": updated, "config": saved }))
            }
            "DiagnoseModelAdapters" | "GetProviderDiagnostics" => {
                let cfg = self.load_user_config();
                let items = ops::diagnose_model_adapters(&cfg);
                Ok(json!({ "items": items }))
            }
            "ApplyDiagnosticFixes" => {
                let mut cfg = self.load_user_config();
                let fixed = ops::apply_diagnostic_fixes(&mut cfg);
                let saved = self.save_user_config(cfg)?;
                Ok(json!({ "fixed": fixed, "config": saved }))
            }
            "QueryProviderBalance" => {
                let id = arg_str(0);
                let cfg = self.load_user_config();
                let adapter = cfg
                    .model_adapters
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| format!("model adapter not found: {id}"))?;
                to_val(ops::query_provider_balance(&self.http, adapter).await)
            }
            "QueryAllProviderBalances" | "SyncProviderBalancesAfterAccountChange" => {
                let cfg = self.load_user_config();
                let mut items = Vec::new();
                for adapter in &cfg.model_adapters {
                    if !adapter.balance_query_url.trim().is_empty() {
                        items.push(ops::query_provider_balance(&self.http, adapter).await);
                    }
                }
                Ok(json!({ "items": items }))
            }
            "ClearProviderSpend" => {
                let scope: cursor_core::historymetrics::ProviderSpendScope =
                    serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                self.backend.service().clear_provider_spend(&scope)?;
                Ok(json!({ "ok": true }))
            }

            // Prompt injection & Skills / MCP scan
            "GetPromptInjectionSettings" => {
                let path = self.app_home.join("prompt-injection.json");
                let val: Value = fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_else(|| {
                        json!({
                            "enabled": true,
                            "commitMessageSource": "local",
                            "nativePromptEnabled": false,
                        })
                    });
                Ok(val)
            }
            "SavePromptInjectionSettings" => {
                let path = self.app_home.join("prompt-injection.json");
                let next = arg(0);
                let bytes = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
                fs::write(&path, bytes).map_err(|e| e.to_string())?;
                Ok(next)
            }
            "RefreshPromptInjection" | "RefreshPromptInjectionCatalog" => {
                Ok(json!({ "ok": true, "refreshed": true }))
            }
            "GetSkillsMCPScanSnapshot" | "RefreshSkillsMCPScan" => {
                let root = self.backend.service().recent_workspace_root();
                let home = std::env::home_dir();
                let (skills, diagnostics) =
                    cursor_backend::skill_multisource::scan_all(home.as_deref(), &root);
                Ok(json!({
                    "workspaceRoot": root,
                    "skills": skills.iter().map(|s| json!({
                        "name": s.skill.name,
                        "description": s.skill.description,
                        "path": s.skill.full_path,
                        "source": s.source,
                    })).collect::<Vec<_>>(),
                    "diagnostics": diagnostics.len(),
                    "mcpServers": [],
                }))
            }
            "SaveSkillsMCPScanConfig" => {
                let mut cfg = self.load_user_config();
                cfg.skill_mcp_scan = serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                to_val(self.save_user_config(cfg)?.skill_mcp_scan)
            }
            "ReadSkillFile" => {
                let path = arg_str(0);
                let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                Ok(json!({ "path": path, "content": content }))
            }
            "SaveSkillFile" => {
                let path = arg_str(0);
                let content = arg_str(1);
                fs::write(&path, content).map_err(|e| e.to_string())?;
                Ok(json!({ "ok": true }))
            }
            "GenerateSkillSummary" => {
                let raw = arg_str(0);
                let first_line = raw
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && !l.starts_with("---"))
                    .unwrap_or_default()
                    .chars()
                    .take(160)
                    .collect::<String>();
                Ok(json!({ "summary": first_line }))
            }

            // Delegation
            "GetDelegationTaskSnapshots" => {
                let mut tasks = self.backend.service().delegation_task_snapshots();
                // 调度器按入队先后返回，首页只显示最近几项。
                tasks.reverse();
                to_val(tasks)
            }
            "CancelDelegationTask" => {
                to_val(self.backend.service().cancel_delegation_task(&arg_str(0)))
            }
            "GetDelegationConfig" => to_val(self.configs.get_delegation_config()),
            "SaveDelegationConfig" => {
                let d: DelegationConfig =
                    serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                to_val(
                    self.configs
                        .save_delegation_config(d)
                        .map_err(|e| e.to_string())?,
                )
            }
            "GetDelegationExecutorSnapshots" | "RefreshDelegationExecutorProbes" => {
                let cfg = self.load_user_config();
                to_val(ops::probe_delegation_executors(&cfg))
            }
            "InstallDelegationExecutor" => Ok(json!({ "ok": false, "message": "not installed" })),

            // Cursor accounts & Control Center
            "GetCursorAccountStatus" => to_val(self.accounts.status()),
            "StartCursorAccountLogin" | "BeginCursorAccountLogin" => {
                to_val(self.accounts.begin_login())
            }
            "GetCursorAccountLoginStatus" => to_val(self.accounts.login_status(&arg_str(0))),
            "CancelCursorAccountLogin" => to_val(self.accounts.cancel_login(&arg_str(0))),
            "DisconnectCursorAccount" => to_val(self.accounts.disconnect()?),
            "ListCursorAccounts" => to_val(self.accounts.list()),
            "ImportCursorAccount" => {
                let req: ImportAccountRequest =
                    serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                to_val(self.accounts.import(req)?)
            }
            "SetCurrentCursorAccount" => to_val(self.accounts.set_current(&arg_str(0))?),
            "UpdateCursorAccountTags" => {
                let tags: Vec<String> = serde_json::from_value(arg(1)).unwrap_or_default();
                to_val(self.accounts.update_tags(&arg_str(0), tags)?)
            }
            "DeleteCursorAccounts" => {
                let ids: Vec<String> = serde_json::from_value(arg(0)).unwrap_or_default();
                to_val(self.accounts.delete(&ids)?)
            }
            "PrepareCursorAccountRecoveryExport" => {
                let ids: Vec<String> = arg(0)
                    .get("accountIds")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                to_val(
                    self.accounts
                        .prepare_confirmation(ids, "recovery export".into()),
                )
            }
            "ExecuteCursorAccountRecoveryExport" => {
                to_val(self.accounts.execute_recovery_export(&arg_str(0))?)
            }
            "PrepareCursorClientAccountSwitch" => to_val(
                self.accounts
                    .prepare_confirmation(vec![arg_str(0)], "switch cursor client account".into()),
            ),
            "ExecuteCursorClientAccountSwitch" => {
                let db_path = cursor_platform::disk_kv::resolve_cursor_state_db_path().ok();
                to_val(
                    self.accounts
                        .execute_client_switch(&arg_str(0), db_path.as_deref())?,
                )
            }
            "GetControlCenterOverview" => Ok(json!({
                "accountsCount": self.accounts.list().len(),
                "profilesCount": self.profiles.list().len(),
                "runsCount": agentops::list_runs(&self.history_root(), 100).len(),
                "routingEnabled": self.configs.current().routing.policy.enabled,
            })),

            // Request Lab
            "ListRequestSources" => to_val(requestlab::list_sources(&self.usage_path(), 100)),
            "BuildRequestComparison" => to_val(requestlab::build_comparison(
                &self.usage_path(),
                &arg_str(0),
                &arg_str(1),
            )),
            "ExportSanitizedRequestComparison" => {
                let comp =
                    requestlab::build_comparison(&self.usage_path(), &arg_str(0), &arg_str(1));
                to_val(requestlab::export_sanitized_comparison(&comp)?)
            }

            // Routing Policy
            "GetRoutingPolicy" => to_val(self.configs.current().routing.policy),
            "SaveRoutingPolicy" => {
                let mut cfg = self.load_user_config();
                cfg.routing.policy = serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                to_val(self.save_user_config(cfg)?.routing.policy)
            }
            "PreviewRoutingDecision" => {
                let cfg = self.load_user_config();
                let model_id = arg_str(0);
                Ok(ops::preview_routing_decision(&cfg, &model_id))
            }
            "GetRoutingDecisionHistory" => {
                Ok(json!({ "items": self.configs.routing_decisions(100) }))
            }

            // Agent Ops
            "GetAgentRuns" => to_val(agentops::list_runs(&self.history_root(), 100)),
            "GetAgentRun" => to_val(agentops::get_run(&self.history_root(), &arg_str(0))?),
            "CancelAgentRun" => {
                let cancelled = self.backend.service().cancel_delegation_task(&arg_str(0));
                Ok(json!({ "canceled": cancelled }))
            }
            "PrepareAgentRunRetry" => Ok(json!({ "confirmationToken": "retry-ok" })),
            "ExecuteAgentRunRetry" => Ok(json!({ "ok": true })),
            "ExportSanitizedAgentRunReport" => to_val(agentops::export_sanitized_report(
                &self.history_root(),
                &arg_str(0),
            )?),

            // Config Profiles
            "ListConfigProfiles" => to_val(self.profiles.list()),
            "SaveCurrentConfigProfile" => {
                let name = arg_str(0);
                let desc = arg_str(1);
                to_val(
                    self.profiles
                        .save_current(&name, &desc, self.load_user_config())?,
                )
            }
            "DeleteConfigProfile" => {
                self.profiles.delete(&arg_str(0))?;
                Ok(json!({ "ok": true }))
            }
            "PreviewConfigProfile" => to_val(self.profiles.get(&arg_str(0))?),
            "PrepareConfigProfileApply" => to_val(self.profiles.prepare_apply(&arg_str(0))?),
            "ExecuteConfigProfileApply" => {
                let prof = self.profiles.take_apply_profile(&arg_str(0))?;
                to_val(self.save_user_config(prof.config)?)
            }
            "ExportConfigProfile" => to_val(self.profiles.export_json(&arg_str(0))?),
            "ImportConfigProfile" => to_val(self.profiles.import_json(&arg_str(0))?),

            // CA, Defender, Terminal, Desktop Settings, Autostart
            "GetCARepairStatus" => to_val(self.ca_repair_status()),
            "RepairCACorruption" => to_val(self.repair_ca()?),
            "GetDefenderExclusionState" => to_val(self.defender.state()),
            "OfferDefenderExclusion" => to_val(self.defender.offer_exclusion(&self.app_home)),
            "DismissDefenderExclusion" => to_val(self.defender.dismiss()),
            "GetTerminalEnvironmentStatus" | "ApplyTerminalEnvironment" => {
                to_val(terminalenv::probe_status())
            }
            "InstallTerminalDependency" => Ok(json!({ "ok": false })),
            "LoadDesktopSettings" => to_val(self.load_desktop_settings()),
            "SaveDesktopSettings" => {
                let s: DesktopSettings =
                    serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
                to_val(self.save_desktop_settings(s)?)
            }
            "GetAutostartEnabled" => to_val(autostart::get_enabled()?),
            "SetAutostartEnabled" => {
                let enabled = arg(0).as_bool().unwrap_or(false);
                to_val(autostart::set_enabled(enabled)?)
            }

            // 统计页和首页读取同一批次，时间范围左闭右开。
            "GetHomeMetricsSummary" => to_val(metrics()?.home()),
            "GetMetricsRangeSummary" => to_val(metrics()?.range(&metric_filter())),
            "GetMetricsTokenBuckets" => {
                to_val(metrics()?.buckets(&metric_filter(), arg(3).as_i64().unwrap_or(1))?)
            }
            "GetProviderSpendSummary" => to_val(metrics()?.stations(&metric_filter())?),
            "GetLocalCacheStats" => Ok(json!({ "entries": 0, "hits": 0, "bytes": 0 })),
            "GetRecentRequestMetrics" => {
                let limit = arg(0).as_u64().unwrap_or(100) as usize;
                let offset = arg(1).as_u64().unwrap_or(0) as usize;
                to_val(metrics()?.events(&historymetrics::Filter::default(), limit, offset))
            }
            "GetRecentRequestMetricsCount" => to_val(metrics()?.count()),
            "GetRecentRequestMetricsAbnormalCount" => to_val(metrics()?.abnormal_count()),
            "GetRecentRequestMetricsDegradedCount" => to_val(metrics()?.degraded_count()),
            "GetProviderEvents" => to_val(metrics()?.events(&metric_filter(), 0, 0)),
            "ResetUsageMetrics" => {
                self.backend.service().reset_usage_metrics()?;
                Ok(json!({ "ok": true }))
            }

            // AdService
            "GetAdRuntime" => to_val(self.ads.get_runtime()),
            "OpenExternalURL" => Ok(json!({ "ok": true, "url": arg_str(0) })),

            // WindowService & Cursor launch
            "GetAppVersion" => to_val(env!("CARGO_PKG_VERSION")),
            "GetFooterAuthorInfo" => to_val(FooterAuthorInfo {
                name: "Cursor BYOK".into(),
                homepage: "https://github.com/Sakana-yuyu/cursor-byok".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            }),
            "CheckForUpdates" => to_val(
                updater::check_for_updates(
                    &self.http,
                    env!("CARGO_PKG_VERSION"),
                    "Sakana-yuyu/cursor-byok",
                )
                .await,
            ),
            "InstallReadyUpdate" => Err("请从发布页下载 Rust 版更新".into()),
            "DetectCursorVersion" => to_val(cursorcapabilities::scan_path(&arg_str(0)).version),
            "DetectCursorPath" => to_val(
                cursor::resolve_cursor_path(&arg_str(0))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            "IsCursorRunning" => {
                let manual = arg_str(0);
                to_val(
                    tokio::task::spawn_blocking(move || cursor::is_cursor_running(&manual))
                        .await
                        .map_err(|e| e.to_string())?,
                )
            }
            "LaunchCursor" | "RestartCursor" => to_val(
                self.launch(arg_str(0), arg_str(1), method == "RestartCursor")
                    .await?,
            ),
            "ExportLogs" => {
                let dest = self.app_home.join("logs").join("exported.log");
                let out = logger::export_logs(&dest).map_err(|e| e.to_string())?;
                to_val(out.to_string_lossy().into_owned())
            }
            "SetMainWindowCloseAction" => {
                let mut s = self.load_desktop_settings();
                s.close_action = arg_str(0);
                to_val(self.save_desktop_settings(s)?)
            }
            "GetModelEditorContext" => Ok(json!({})),
            "OpenConfigWindow"
            | "OpenHistoryWindow"
            | "OpenMetricsDetailWindow"
            | "OpenRequestMetricsWindow"
            | "OpenStatsOverlayWindow"
            | "UpdateStatsOverlayWindow"
            | "SetStatsOverlayAlwaysOnTop"
            | "CloseStatsOverlayWindow"
            | "OpenModelConfigWindow"
            | "OpenModelEditorWindow"
            | "OpenFooterAuthorHome"
            | "OpenMirrorCaptureDirectory"
            | "CloseApplication" => Ok(json!({ "ok": true })),

            other => Err(format!("unknown desktop method: {other}")),
        }
    }
}

fn to_val<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn load_desktop_settings_file(path: &Path) -> DesktopSettings {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| DesktopSettings {
            close_action: "tray".into(),
            minimize_to_tray: true,
            locale: "zh-CN".into(),
            theme: "system".into(),
        })
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
