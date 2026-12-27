//! Local HTTP/Connect backend server & lifecycle host (Go `internal/backend/host.go`
//! and `internal/backend/server/*`).

mod agent_transport;
pub mod compat;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::{
    Router,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get, post},
};
use cursor_proto::aiserver::v1::{
    BidiAppendRequest, ClassifyDraftRequest, WriteGitCommitMessageRequest,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::ConfigManager;
use crate::connect;
use crate::provider_launcher::RouterProviderLauncher;
use crate::service::ForwarderService;
use compat::{
    ControlPlaneAuth, NoControlPlaneAuth, allowed_model_intents_payload, available_models_payload,
    build_upstream_http_client, connect_json_response, connect_proto_response,
    default_model_payload, forward_to_upstream, server_config_payload, server_time_payload,
    usable_models_payload,
};

pub const HEALTH_PATH: &str = "/healthz";

/// Shared state mounted into every Axum route handler.
pub struct AppState {
    pub configs: Arc<ConfigManager>,
    pub service: Arc<ForwarderService<RouterProviderLauncher>>,
    pub http: reqwest::Client,
    pub control_plane_auth: Arc<dyn ControlPlaneAuth>,
}

/// Manages the lifecycle of the local HTTP/Connect backend server.
pub struct BackendHost {
    configs: Arc<ConfigManager>,
    service: Arc<ForwarderService<RouterProviderLauncher>>,
    control_plane_auth: Arc<dyn ControlPlaneAuth>,
    http: reqwest::Client,
    listen_addr: RwLock<String>,
    last_error: RwLock<Option<String>>,
    running: Mutex<Option<RunningServer>>,
}

struct RunningServer {
    shutdown_tx: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl BackendHost {
    /// Creates a new `BackendHost` using the given history directory and config manager.
    pub fn new(
        history_root: impl Into<PathBuf>,
        configs: Arc<ConfigManager>,
        control_plane_auth: Option<Arc<dyn ControlPlaneAuth>>,
    ) -> Result<Self, String> {
        let listen_addr = configs.current().backend_listen_addr.clone();
        let service = Arc::new(ForwarderService::new(history_root, Arc::clone(&configs))?);
        Ok(Self {
            configs,
            service,
            control_plane_auth: control_plane_auth.unwrap_or_else(|| Arc::new(NoControlPlaneAuth)),
            http: build_upstream_http_client(),
            listen_addr: RwLock::new(listen_addr),
            last_error: RwLock::new(None),
            running: Mutex::new(None),
        })
    }

    pub fn configs(&self) -> &Arc<ConfigManager> {
        &self.configs
    }

    pub fn service(&self) -> &Arc<ForwarderService<RouterProviderLauncher>> {
        &self.service
    }

    pub fn listen_addr(&self) -> String {
        self.listen_addr
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn base_url(&self) -> String {
        let addr = self.listen_addr();
        if addr.trim().is_empty() {
            String::new()
        } else {
            format!("http://{addr}")
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Builds the complete Axum router for the local backend (also usable in tests).
    pub fn router(&self) -> Router {
        build_router(Arc::new(AppState {
            configs: Arc::clone(&self.configs),
            service: Arc::clone(&self.service),
            http: self.http.clone(),
            control_plane_auth: Arc::clone(&self.control_plane_auth),
        }))
    }

    /// Starts listening on the configured `backend_listen_addr`.
    pub async fn start(&self) -> Result<SocketAddr, String> {
        if self.is_running() {
            return Err("backend is already running".into());
        }
        let configured = self.configs.current().backend_listen_addr;
        let listener = TcpListener::bind(&configured).await.map_err(|err| {
            let msg = if err.kind() == std::io::ErrorKind::AddrInUse {
                format!("本地监听地址 {configured} 已被占用。")
            } else {
                format!("监听内置后端 {configured} 失败: {err}")
            };
            *self.last_error.write().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
            msg
        })?;
        let bound_addr = listener.local_addr().map_err(|e| e.to_string())?;
        *self.listen_addr.write().unwrap_or_else(|e| e.into_inner()) = bound_addr.to_string();
        *self.last_error.write().unwrap_or_else(|e| e.into_inner()) = None;

        let router = self.router();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let usage = Arc::clone(self.service.usage());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    // 小批次也需及时持久化，关闭服务时由服务层执行最后一次写入。
                    let mut shutdown = shutdown_rx;
                    loop {
                        tokio::select! {
                            _ = &mut shutdown => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                                if usage.pending_len() != 0 {
                                    let store = Arc::clone(&usage);
                                    if !matches!(tokio::task::spawn_blocking(move || store.flush()).await, Ok(Ok(()))) {
                                        eprintln!("统计记录写入失败，将在下一批重试");
                                    }
                                }
                            }
                        }
                    }
                })
                .await;
        });

        *self.running.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(RunningServer { shutdown_tx, task });
        Ok(bound_addr)
    }

    /// Gracefully shuts down active streams and stops the HTTP server.
    pub async fn stop(&self) {
        self.service.shutdown();
        let running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(server) = running {
            let _ = server.shutdown_tx.send(());
            let _ = tokio::time::timeout(Duration::from_secs(5), server.task).await;
        }
    }

    /// Performs a loopback HTTP health check against `/healthz`.
    pub async fn health_check(&self) -> Result<(), String> {
        let base = self.base_url();
        if base.is_empty() {
            return Err("backend listen address is empty".into());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .get(format!("{base}{HEALTH_PATH}"))
            .send()
            .await
            .map_err(|e| format!("health check failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("health check returned {}", resp.status()));
        }
        Ok(())
    }
}

/// Constructs the full Axum router with all Connect, Agent, Ai, Dashboard,
/// Repository, Upload, Auth, Tab, and External API routes.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(HEALTH_PATH, get(|| async { "ok" }))
        // Agent contract & external BYOK API
        .route(
            "/agent/v1/health",
            get(|| async { connect_json_response(StatusCode::OK, json!({ "ok": true })) }),
        )
        .route("/agent/v1/models", get(handle_agent_contract_models))
        .route(
            "/byok/v1/health",
            get(|| async { connect_json_response(StatusCode::OK, json!({ "ok": true })) }),
        )
        .route("/byok/v1/models", get(handle_byok_models))
        .route(
            "/byok/v1/chat/completions",
            post(|State(s): State<Arc<AppState>>, req: Request| async move {
                crate::externalapi::forward_native(
                    &s.configs,
                    &s.http,
                    crate::externalapi::ExternalProtocol::Chat,
                    req,
                )
                .await
            }),
        )
        .route(
            "/byok/v1/responses",
            post(|State(s): State<Arc<AppState>>, req: Request| async move {
                crate::externalapi::forward_native(
                    &s.configs,
                    &s.http,
                    crate::externalapi::ExternalProtocol::Responses,
                    req,
                )
                .await
            }),
        )
        .route(
            "/byok/v1/messages",
            post(|State(s): State<Arc<AppState>>, req: Request| async move {
                crate::externalapi::forward_native(
                    &s.configs,
                    &s.http,
                    crate::externalapi::ExternalProtocol::Messages,
                    req,
                )
                .await
            }),
        )
        .route("/ads/{*asset}", get(handle_ads_asset))
        // Core Cursor Agent & Bidi Connect procedures
        .route(
            "/aiserver.v1.BidiService/BidiAppend",
            post(handle_bidi_append),
        )
        .route(
            "/agent.v1.AgentService/RunSSE",
            post(agent_transport::run_sse),
        )
        .route("/agent.v1.AgentService/Run", post(agent_transport::run))
        .route(
            "/agent.v1.AgentService/RunPoll",
            post(agent_transport::run_poll),
        )
        .route(
            "/aiserver.v1.ComposerSuggestionsService/ClassifyDraft",
            post(handle_classify_draft),
        )
        .route(
            "/aiserver.v1.AiService/WriteGitCommitMessage",
            post(handle_write_commit_message),
        )
        .route(
            "/aiserver.v1.AiService/WriteGitBranchName",
            post(handle_tab_forward),
        )
        // Model catalog & server config compat endpoints (binary protobuf + JSON Connect)
        .route(
            "/aiserver.v1.AiService/ServerTime",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.ServerTimeResponse",
                    server_time_payload(),
                )
            }),
        )
        .route(
            "/aiserver.v1.AiService/GetServerConfig",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.GetServerConfigResponse",
                    server_config_payload(),
                )
            }),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.GetServerConfigResponse",
                    server_config_payload(),
                )
            }),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.AvailableModelsResponse",
                        available_models_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.GetUsableModelsResponse",
                        usable_models_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.GetUsableModelsResponse",
                        usable_models_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.GetDefaultModelResponse",
                        default_model_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.GetDefaultModelForCliResponse",
                        default_model_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "aiserver.v1.GetDefaultModelForCliResponse",
                        default_model_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/agent.v1.AgentService/GetAllowedModelIntents",
            post(
                |headers: HeaderMap, State(s): State<Arc<AppState>>| async move {
                    connect_proto_response(
                        &headers,
                        StatusCode::OK,
                        "agent.v1.GetAllowedModelIntentsResponse",
                        allowed_model_intents_payload(&s.configs),
                    )
                },
            ),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.GetDefaultModelNudgeDataResponse",
                    json!({}),
                )
            }),
        )
        .route(
            "/aiserver.v1.AnalyticsService/SubmitLogs",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.SubmitLogsResponse",
                    json!({}),
                )
            }),
        )
        .route(
            "/aiserver.v1.AnalyticsService/TrackEvents",
            post(|headers: HeaderMap| async move {
                connect_proto_response(
                    &headers,
                    StatusCode::OK,
                    "aiserver.v1.TrackEventsResponse",
                    json!({}),
                )
            }),
        )
        .route("/v1/traces", post(|| async { StatusCode::OK }))
        // 正常请求由代理直接交给官方。直接访问本地端口时不构造账号、订阅和支付结果。
        .route(
            "/auth/{*method}",
            any(|| async { StatusCode::UNAUTHORIZED }),
        )
        .route(
            "/oauth/{*method}",
            any(|| async { StatusCode::UNAUTHORIZED }),
        )
        .route(
            "/aiserver.v1.AuthService/{*method}",
            any(|| async { StatusCode::UNAUTHORIZED }),
        )
        .route(
            "/aiserver.v1.DashboardService/GetManagedSkills",
            post(handle_control_plane),
        )
        .route(
            "/aiserver.v1.DashboardService/{*method}",
            any(|| async { StatusCode::UNAUTHORIZED }),
        )
        // 代码索引服务
        .route(
            "/aiserver.v1.RepositoryService/{*procedure}",
            post(handle_repository_service),
        )
        .route(
            "/aiserver.v1.UploadService/{*procedure}",
            post(handle_upload_service),
        )
        // Tab completion & FileSync forwarding
        .route("/aiserver.v1.AiService/StreamCpp", post(handle_tab_forward))
        .route(
            "/aiserver.v1.AiService/StreamNextCursorPrediction",
            post(handle_tab_forward),
        )
        .route(
            "/aiserver.v1.AiService/GetCppEditClassification",
            post(handle_tab_forward),
        )
        .route(
            "/aiserver.v1.AiService/RefreshTabContext",
            post(handle_tab_forward),
        )
        .route("/aiserver.v1.AiService/CppConfig", post(handle_tab_forward))
        .route(
            "/aiserver.v1.AiService/CppEditHistoryStatus",
            post(handle_tab_forward),
        )
        .route("/aiserver.v1.AiService/CppAppend", post(handle_tab_forward))
        .route(
            "/aiserver.v1.AiService/CppEditHistoryAppend",
            post(handle_tab_forward),
        )
        .route(
            "/aiserver.v1.AiService/ReportAiCodeChangeMetrics",
            post(handle_tab_forward),
        )
        .route(
            "/aiserver.v1.CppService/{*procedure}",
            post(handle_tab_forward),
        )
        .route(
            "/aiserver.v1.FileSyncService/{*procedure}",
            post(handle_tab_forward),
        )
        .with_state(state)
}

async fn handle_ads_asset(
    State(state): State<Arc<AppState>>,
    AxumPath(asset): AxumPath<String>,
) -> Response {
    let clean = asset.trim_start_matches('/');
    if clean.is_empty() || clean.contains("..") || clean.contains('\\') {
        return connect_json_response(StatusCode::NOT_FOUND, json!({ "error": "not found" }));
    }
    let ads_dir = state
        .service
        .history_root()
        .parent()
        .unwrap_or_else(|| state.service.history_root())
        .join("ads");
    let path = ads_dir.join(clean);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let ct = if clean.ends_with(".png") {
                "image/png"
            } else if clean.ends_with(".jpg") || clean.ends_with(".jpeg") {
                "image/jpeg"
            } else if clean.ends_with(".webp") {
                "image/webp"
            } else if clean.ends_with(".svg") {
                "image/svg+xml"
            } else {
                "application/octet-stream"
            };
            let mut resp = Response::new(axum::body::Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static(ct),
            );
            resp
        }
        Err(_) => connect_json_response(StatusCode::NOT_FOUND, json!({ "error": "not found" })),
    }
}

async fn handle_agent_contract_models(State(state): State<Arc<AppState>>) -> Response {
    connect_json_response(
        StatusCode::OK,
        json!({ "models": state.service.agent_contract_models() }),
    )
}

async fn handle_byok_models(State(state): State<Arc<AppState>>) -> Response {
    let models: Vec<Value> = state
        .service
        .agent_contract_models()
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.provider,
                "display_name": m.name,
                "model_id": m.model_id,
            })
        })
        .collect();
    connect_json_response(StatusCode::OK, json!({ "object": "list", "data": models }))
}

async fn handle_bidi_append(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let service = Arc::clone(&state.service);
    connect::unary(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |headers: HeaderMap, payload: BidiAppendRequest| {
            let service = Arc::clone(&service);
            async move {
                service
                    .handle_bidi_append_from(&payload, agent_transport::is_grok_build(&headers))
                    .await
                    .map_err(|msg| connect::ConnectError::new(connect::Code::InvalidArgument, msg))
            }
        },
    )
    .await
}

async fn handle_classify_draft(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let service = Arc::clone(&state.service);
    connect::unary(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |_headers: HeaderMap, payload: ClassifyDraftRequest| {
            let service = Arc::clone(&service);
            async move {
                service
                    .classify_draft(&payload)
                    .map_err(|msg| connect::ConnectError::new(connect::Code::InvalidArgument, msg))
            }
        },
    )
    .await
}

async fn handle_write_commit_message(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let service = Arc::clone(&state.service);
    let language = "zh-CN".to_string();
    connect::unary(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |_headers: HeaderMap, payload: WriteGitCommitMessageRequest| {
            let service = Arc::clone(&service);
            let language = language.clone();
            async move {
                service
                    .write_git_commit_message(&payload, &language)
                    .await
                    .map_err(|msg| connect::ConnectError::new(connect::Code::Internal, msg))
            }
        },
    )
    .await
}

async fn handle_tab_forward(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let cfg = state.configs.current();
    // 补全和同步请求可能包含工作区源码，必须先由用户指定接收服务。
    let base = cfg.tab_server.base_url.trim();
    if base.is_empty() {
        return connect_json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "请先配置补全服务地址"}),
        );
    }
    let Ok(url) = url::Url::parse(base) else {
        return connect_json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "补全服务地址无效"}),
        );
    };
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host == "localhost",
        _ => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return connect_json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "补全服务仅支持 HTTPS 或本机 HTTP 地址"}),
        );
    }
    forward_to_upstream(&state.http, base, req, None).await
}

async fn handle_repository_service(
    State(state): State<Arc<AppState>>,
    AxumPath(procedure): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let proc_name = procedure.trim_start_matches('/');
    let (proto_type, payload) = match proc_name {
        "FastRepoInitHandshakeV2" | "FastRepoInitHandshake" => {
            let repo_id = format!("local-repo-{}", state.service.recent_workspace_root().len());
            let _ = state.service.codebase_index().ensure_repository_indexed(
                crate::codebase_index::RepositoryState {
                    codebase_id: repo_id.clone(),
                    repo: repo_id.clone(),
                    target_dir: state.service.recent_workspace_root(),
                    status: crate::codebase_index::STATUS_READY.into(),
                    ..Default::default()
                },
            );
            (
                "aiserver.v1.FastRepoInitHandshakeResponse",
                json!({ "status": "FAST_REPO_INIT_HANDSHAKE_STATUS_SUCCESS", "codebaseId": repo_id }),
            )
        }
        "FastRepoSyncComplete" => (
            "aiserver.v1.FastRepoSyncCompleteResponse",
            json!({ "status": "FAST_REPO_SYNC_COMPLETE_STATUS_SUCCESS" }),
        ),
        "GetUploadLimits" => (
            "aiserver.v1.GetUploadLimitsResponse",
            json!({
                "maxConcurrentUploads": 16,
                "maxFilesPerUpload": 1000,
                "maxTotalFiles": 50000,
            }),
        ),
        "GetCopyStatus" => (
            "aiserver.v1.GetCopyStatusResponse",
            json!({ "status": "COPY_STATUS_SUCCEEDED" }),
        ),
        "RepositoryStatus" | "BatchRepositoryStatus" => (
            "aiserver.v1.RepositoryStatusResponse",
            json!({ "status": "REPOSITORY_STATUS_SYNCED" }),
        ),
        _ => ("", json!({})),
    };
    connect_proto_response(&headers, StatusCode::OK, proto_type, payload)
}

async fn handle_upload_service(
    AxumPath(procedure): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let proc_name = procedure.trim_start_matches('/');
    let (proto_type, payload) = match proc_name {
        "UploadDocumentation" => (
            "aiserver.v1.UploadResponse",
            json!({ "status": "UPLOAD_STATUS_SUCCESS" }),
        ),
        "UploadedStatus" => (
            "aiserver.v1.UploadedStatusResponse",
            json!({ "status": "UPLOAD_STATUS_SUCCESS" }),
        ),
        _ => ("", json!({})),
    };
    connect_proto_response(&headers, StatusCode::OK, proto_type, payload)
}

async fn handle_control_plane(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if state.control_plane_auth.signed_in()
        && let Ok(auth) = state.control_plane_auth.authorization_header()
    {
        return forward_to_upstream(&state.http, "https://api2.cursor.sh", req, Some(&auth)).await;
    }
    connect_json_response(
        StatusCode::UNAUTHORIZED,
        json!({"error": "请使用客户端官方登录"}),
    )
}
