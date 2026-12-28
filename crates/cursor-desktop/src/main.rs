//! Cursor BYOK Tauri v2 desktop application entry point (replaces Go `main.go` + `internal/app`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

#[cfg(windows)]
mod grok_picker;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use cursor_client::ClientService;
use serde_json::{Value, json};
use tauri::{
    Emitter as _, Manager as _, RunEvent, WebviewUrl, WebviewWindowBuilder,
    menu::{MenuBuilder, MenuItemBuilder},
    tray::TrayIconBuilder,
};

struct DesktopState {
    #[cfg(windows)]
    picker: grok_picker::Picker,
    client: Arc<ClientService>,
    editor_context: std::sync::Mutex<Value>,
}

fn open_system_target(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let program = "xdg-open";
    Command::new(program)
        .arg(target)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// 仅通知一次。配置由有权限的窗口自行刷新，避免把渠道凭据广播给选模窗口。
fn notify_config_changed(app: &tauri::AppHandle) {
    let _ = app.emit("user-config:changed", true);
}

#[tauri::command]
async fn invoke_desktop_method(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopState>,
    method: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    #[cfg(windows)]
    if window.label().starts_with("grok-picker-") {
        if method == "GrokPickerAction" {
            return state
                .picker
                .action(window.label(), args.first().unwrap_or(&Value::Null));
        }
        if method != "OpenModelConfigWindow" {
            return Err("选模窗口不支持此操作".into());
        }
    }
    // 原生操作必须作用于调用窗口，子窗口不能关闭、移动或最小化主窗口。
    let action = match method.as_str() {
        "WindowMinimise" => Some(window.minimize()),
        "WindowMaximise" => Some(window.maximize()),
        "WindowUnMaximise" => Some(window.unmaximize()),
        "WindowToggleMaximise" => Some(window.is_maximized().and_then(|max| {
            if max {
                window.unmaximize()
            } else {
                window.maximize()
            }
        })),
        "WindowIsMaximised" => {
            return window
                .is_maximized()
                .map(Value::Bool)
                .map_err(|e| e.to_string());
        }
        "WindowClose" => Some(window.close()),
        "WindowHide" => Some(window.hide()),
        "StartWindowDragging" => Some(window.start_dragging()),
        _ => None,
    };
    if let Some(result) = action {
        return result
            .map(|_| json!({ "ok": true }))
            .map_err(|e| e.to_string());
    }
    match method.as_str() {
        "CloseApplication" => {
            state.client.begin_shutdown();
            app.exit(0);
            return Ok(json!({ "ok": true }));
        }
        "OpenExternalURL" => {
            let url = args
                .first()
                .and_then(Value::as_str)
                .and_then(|s| tauri::Url::parse(s).ok())
                .filter(|u| {
                    matches!(u.scheme(), "http" | "https")
                        && u.host().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                })
                .ok_or("只支持打开网页链接")?;
            open_system_target(url.as_str())?;
            return Ok(json!({ "ok": true }));
        }
        "OpenFooterAuthorHome" => {
            open_system_target("https://github.com/Sakana-yuyu/cursor-byok")?;
            return Ok(json!({ "ok": true }));
        }
        "OpenMirrorCaptureDirectory" => {
            let status = state.client.mirror_capture_status();
            std::fs::create_dir_all(&status.log_dir).map_err(|e| e.to_string())?;
            open_system_target(&status.log_dir)?;
            return Ok(json!({ "ok": true }));
        }
        "GetModelEditorContext" => {
            if window.label() != "model-editor" {
                return Err("请在模型编辑窗口读取配置".into());
            }
            return Ok(state
                .editor_context
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take());
        }
        "OpenConfigWindow"
        | "OpenHistoryWindow"
        | "OpenMetricsDetailWindow"
        | "OpenRequestMetricsWindow"
        | "OpenModelConfigWindow"
        | "OpenModelEditorWindow" => {
            let (label, title, route) = match method.as_str() {
                "OpenConfigWindow" => ("settings", "Settings", "index.html#/settings"),
                "OpenHistoryWindow" => ("history", "History", "index.html#/request-metrics"),
                "OpenMetricsDetailWindow" => (
                    "metrics-detail",
                    "Metrics Detail",
                    "index.html#/metrics-detail",
                ),
                "OpenRequestMetricsWindow" => (
                    "request-metrics",
                    "Request Metrics",
                    "index.html#/request-metrics",
                ),
                "OpenModelConfigWindow" => {
                    ("model-config", "Model Config", "index.html#/model-config")
                }
                _ => ("model-editor", "Model Editor", "index.html#/model-editor"),
            };
            if let Some(existing) = app.get_webview_window(label) {
                existing.unminimize().map_err(|e| e.to_string())?;
                existing.show().map_err(|e| e.to_string())?;
                existing.set_focus().map_err(|e| e.to_string())?;
                if label == "model-editor" {
                    return Err("请先保存或关闭已打开的模型编辑窗口".into());
                }
            } else {
                if label == "model-editor" {
                    *state
                        .editor_context
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = json!({
                        "index": args.first().and_then(Value::as_i64).unwrap_or(-1),
                        "adapterJSON": args.get(1).and_then(Value::as_str).unwrap_or("{}"),
                    });
                }
                WebviewWindowBuilder::new(&app, label, WebviewUrl::App(route.into()))
                    .title(title)
                    .decorations(false)
                    .inner_size(980.0, 700.0)
                    .min_inner_size(900.0, 620.0)
                    .build()
                    .map_err(|e| e.to_string())?;
            }
            return Ok(json!({ "ok": true }));
        }
        "OpenStatsOverlayWindow" => {
            if let Some(existing) = app.get_webview_window("stats-overlay") {
                let _ = existing.show();
                let _ = existing.set_focus();
            } else {
                let _ = WebviewWindowBuilder::new(
                    &app,
                    "stats-overlay",
                    WebviewUrl::App("index.html#/stats-overlay".into()),
                )
                .title("实时统计")
                .decorations(false)
                .inner_size(360.0, 220.0)
                .always_on_top(true)
                .build();
            }
            return Ok(json!({ "ok": true }));
        }
        "CloseStatsOverlayWindow" => {
            if let Some(w) = app.get_webview_window("stats-overlay") {
                let _ = w.close();
            }
            return Ok(json!({ "ok": true }));
        }
        "SetStatsOverlayAlwaysOnTop" => {
            let on_top = args.first().and_then(Value::as_bool).unwrap_or(true);
            if let Some(w) = app.get_webview_window("stats-overlay") {
                let _ = w.set_always_on_top(on_top);
            }
            return Ok(json!({ "ok": true }));
        }
        _ => {}
    }

    let result = state.client.invoke(&method, args).await;
    if matches!(method.as_str(), "LaunchCursor" | "RestartCursor") {
        let _ = app.emit("proxy:state", state.client.get_state());
        #[cfg(windows)]
        if let Ok(launch) = &result {
            state.picker.launch(&app, &state.client, launch);
        }
    }
    let result = result?;
    match method.as_str() {
        "StartProxy" | "StopProxy" | "RepairProxySettings" => {
            let _ = app.emit("proxy:state", state.client.get_state());
        }
        "SaveUserConfig" | "ExecuteConfigProfileApply" => {
            notify_config_changed(&app);
        }
        "TestModelAdapter" => {
            let _ = app.emit("model-adapter-test:updated", &result);
        }
        "QueryAllProviderBalances" | "SyncProviderBalancesAfterAccountChange" => {
            let _ = app.emit("provider-balances-synced", &result);
        }
        _ => {}
    }
    Ok(result)
}

fn resolve_app_home() -> PathBuf {
    cursor_platform::appdata::AppPaths::from_env().root()
}

fn main() {
    let app_home = resolve_app_home();
    let client = match ClientService::new(&app_home) {
        Ok(client) => Arc::new(client),
        Err(error) => {
            // YAML 解析错误可能包含配置原文，启动提示只说明需要检查的字段。
            let hint = if error.contains("tooltipData") {
                "请在 config.yaml 中补全模型的 tooltipData 字段。"
            } else if error.contains("用户配置") || error.contains("模型适配器") {
                "请检查 config.yaml 的格式与模型必填字段，或恢复最近的可用备份。"
            } else {
                "请检查数据目录的访问权限与剩余空间。"
            };
            let description = format!("{hint}\n\n数据目录\n{}", app_home.display());
            #[cfg(windows)]
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Cursor 助手启动失败")
                .set_description(&description)
                .show();
            #[cfg(not(windows))]
            eprintln!("{description}");
            std::process::exit(1);
        }
    };
    let client_for_window = Arc::clone(&client);
    let client_for_exit = Arc::clone(&client);

    let app = tauri::Builder::default()
        .manage(DesktopState {
            #[cfg(windows)]
            picker: grok_picker::Picker::default(),
            client,
            editor_context: std::sync::Mutex::new(Value::Null),
        })
        .on_window_event(move |window, event| {
            if window.label() == "main"
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
            {
                let settings = client_for_window.load_desktop_settings();
                if !client_for_window.is_quitting() {
                    api.prevent_close();
                    if settings.close_action.eq_ignore_ascii_case("quit") {
                        client_for_window.begin_shutdown();
                        window.app_handle().exit(0);
                    } else {
                        let _ = window.hide();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![invoke_desktop_method])
        .setup(|app| {
            #[cfg(target_os = "windows")]
            if let Some(window) = app.get_webview_window("main") {
                window.set_decorations(false)?;
            }

            let show_item = MenuItemBuilder::with_id("show", "显示主窗口").build(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "退出").build(app)?;
            let menu = MenuBuilder::new(app)
                .items(&[&show_item, &quit_item])
                .build()?;

            let icon = app.default_window_icon().cloned().ok_or("缺少托盘图标")?;
            let _tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&menu)
                .tooltip("Cursor BYOK")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => {
                        app.state::<DesktopState>().client.begin_shutdown();
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Tauri application");

    app.run(move |_app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            client_for_exit.begin_shutdown();
            let client = Arc::clone(&client_for_exit);
            tauri::async_runtime::block_on(async move {
                let _ = client.stop_proxy().await;
            });
        }
    });
}
