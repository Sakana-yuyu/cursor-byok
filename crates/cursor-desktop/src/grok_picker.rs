//! Windows 对话选模。界面只提交当前面板内的下标，提交时再次检查进程、会话、模型和资料。
use cursor_client::ClientService;
use cursor_core::runtime::GrokBuildMenu;
use cursor_grok_windows::{Anchor, Scanner, foreground, hide_button, show_button};
use cursor_integrations::{
    cursor::has_grok_build_engine,
    grokpicker::{panel_choice, panel_data},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, EventTarget, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

#[derive(Default)]
pub(super) struct Picker(Mutex<Option<(String, SyncSender<Value>)>>);

impl Picker {
    pub fn launch(&self, app: &AppHandle, client: &Arc<ClientService>, result: &Value) {
        let Some(pid) = result["pid"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            return;
        };
        let Some(path) = result["cursorPath"].as_str().map(Path::new) else {
            return;
        };
        if !client.configs().routes_locally()
            || !has_grok_build_engine(path)
            || client.is_quitting()
        {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(8);
        let label = format!("grok-picker-{pid}");
        // 替换发送端会结束上一轮跟踪，窗口由原工作线程自行销毁。
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((label.clone(), tx));
        let (app, client, path) = (app.clone(), Arc::clone(client), path.to_owned());
        std::thread::spawn(move || {
            let Some(mut scanner) = Scanner::attach(pid, &path) else {
                return;
            };
            watch(&app, &client, &mut scanner, &label, rx);
        });
    }

    pub fn action(&self, label: &str, action: &Value) -> Result<Value, String> {
        let active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some((target, tx)) = active.as_ref() else {
            return Err("选模窗口已关闭".into());
        };
        if target != label || !action.is_object() || action.to_string().len() > 512 {
            return Err("选模操作无效".into());
        }
        tx.try_send(action.clone())
            .map_err(|_| "选模窗口已关闭或忙碌")?;
        Ok(Value::Null)
    }
}

#[derive(PartialEq, Eq)]
struct View {
    anchor: Anchor,
    menu: GrokBuildMenu,
}

fn inspect(client: &ClientService, scanner: &mut Scanner, own: isize) -> Option<View> {
    let anchor = scanner.current(own)?;
    if !client.service_running() {
        return None;
    }
    let menu = client
        .configs()
        .grok_chat_menu(&client.configs().current(), &anchor.chat);
    (menu.enabled && !menu.models.is_empty()).then_some(View { anchor, menu })
}

struct Panel {
    win: WebviewWindow,
    handle: isize,
    ready: bool,
    opened: bool,
    seq: u64,
    shown: Option<View>,
}

impl Panel {
    fn new(app: &AppHandle, label: &str) -> tauri::Result<Self> {
        let win = WebviewWindowBuilder::new(app, label, WebviewUrl::App("grok-picker.html".into()))
            .title("Grok Build 本地模型")
            .visible(false)
            .focused(false)
            .transparent(true)
            .decorations(false)
            .resizable(false)
            .skip_taskbar(true)
            .shadow(false)
            .always_on_top(true)
            .inner_size(184.0, 26.0)
            .build()?;
        let handle = win.hwnd()?.0 as isize;
        Ok(Self {
            win,
            handle,
            ready: false,
            opened: false,
            seq: 0,
            shown: None,
        })
    }

    fn hide(&mut self) {
        if self.shown.take().is_some() {
            hide_button(self.handle);
        }
        self.opened = false;
    }

    fn render(&mut self, view: View, open: bool) {
        let a = &view.anchor;
        let (box_, above, left) = if open {
            a.popup()
        } else {
            (a.button, false, false)
        };
        self.seq = self.seq.wrapping_add(1);
        let mut data = panel_data(&view.menu, !a.chat.is_empty());
        data["token"] = json!(self.seq);
        data["trigger"] = json!(!open);
        data["above"] = json!(above);
        data["left"] = json!(left);
        let target = EventTarget::webview_window(self.win.label());
        if self.win.emit_to(target, "grok-picker:open", data).is_err()
            || !show_button(self.handle, box_)
        {
            self.hide();
            return;
        }
        self.opened = open;
        self.shown = Some(view);
    }
}

fn watch(
    app: &AppHandle,
    client: &ClientService,
    scanner: &mut Scanner,
    label: &str,
    rx: Receiver<Value>,
) {
    let mut panel: Option<Panel> = None;
    while !client.is_quitting() && scanner.alive() {
        let action = match rx.recv_timeout(Duration::from_millis(320)) {
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => Value::Null,
            Ok(v) => v,
        };
        if client.is_quitting() || !scanner.alive() {
            break;
        }
        let own = panel.as_ref().map_or(0, |p| p.handle);
        let view = inspect(client, scanner, own).or_else(|| {
            // 辅助功能切换焦点会短暂出现过渡窗口。仅为已显示的菜单复核一次，
            // 必须重新取得相同宿主、会话和可用模型，不能凭上次坐标提交选择。
            panel.as_ref()?.shown.as_ref()?;
            std::thread::sleep(Duration::from_millis(64));
            inspect(client, scanner, own)
        });
        let Some(view) = view else {
            if let Some(p) = &mut panel {
                if action["kind"] == "ready" {
                    p.ready = true;
                }
                p.hide();
            }
            continue;
        };
        if panel.is_none() {
            let Ok(p) = Panel::new(app, label) else { break };
            panel = Some(p);
            continue;
        }
        let Some(p) = panel.as_mut() else { continue };
        if action["kind"] == "ready" {
            p.ready = true;
        }
        if !p.ready {
            continue;
        }
        if p.shown.as_ref() != Some(&view) {
            if p.opened {
                p.hide();
            }
            p.render(view, false);
            continue;
        }
        if p.opened && foreground() != p.handle {
            p.hide();
            continue;
        }
        if action["token"].as_u64() != Some(p.seq) {
            continue;
        }
        let kind = action["kind"].as_str().unwrap_or_default();
        if !p.opened {
            if kind == "open" {
                p.render(view, true);
                if p.opened {
                    scanner.focus_picker(p.handle, true);
                }
            }
            continue;
        }
        // 仅提交本次选模菜单中的操作，切回宿主后再等待下一次定位。
        if kind != "more" {
            scanner.focus_picker(p.handle, false);
        }
        p.hide();
        if kind == "dismiss" || kind == "more" {
            continue;
        }
        let Some(choice) = panel_choice(&view.menu, &action) else {
            continue;
        };
        if client.is_quitting() || !client.service_running() {
            continue;
        }
        if let Ok(Some(_)) =
            client
                .configs()
                .choose_grok_model(&view.anchor.chat, &view.menu, choice)
        {
            super::notify_config_changed(app);
        }
    }
    if let Some(p) = panel
        && !client.is_quitting()
    {
        let _ = p.win.destroy();
    }
}
