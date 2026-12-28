//! 所有 Win32 句柄和 UI Automation 接口都留在同一个工作线程。
use super::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::Path};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
        },
        System::{Com::*, Threading::*, Variant::VARIANT},
        UI::{
            Accessibility::*, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::*,
        },
    },
    core::{PWSTR, Result},
};

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // 与本线程成功的 CoInitializeEx 配对，所有 COM 对象都先释放。
        unsafe {
            CoUninitialize();
        }
    }
}
struct Process(HANDLE);
impl Process {
    fn matches(&self, path: &Path) -> bool {
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // 缓冲区及长度同时传给系统，超长或不可读的路径不命中。
        unsafe {
            if QueryFullProcessImageNameW(
                self.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_err()
            {
                return false;
            }
        }
        let Some(raw) = buf.get(..len as usize) else {
            return false;
        };
        let actual = OsString::from_wide(raw);
        if actual.eq_ignore_ascii_case(path.as_os_str()) {
            return true;
        }
        if Path::new(&actual)
            .file_name()
            .is_none_or(|s| !s.eq_ignore_ascii_case("Cursor.exe"))
        {
            return false;
        }
        matches!((Path::new(&actual).canonicalize(),path.canonicalize()),(Ok(a),Ok(b)) if a==b)
    }
}

/// 只计入所选安装目录的 Electron 主窗口，避免误重启另一个版本或把后台子进程当作可用窗口。
pub fn has_editor_window(path: &Path) -> bool {
    !editor_windows(path).is_empty()
}

fn editor_windows(path: &Path) -> Vec<(HWND, Process)> {
    let mut windows = Vec::new();
    let mut previous = None;
    // 仅查询窗口所属进程的映像路径，不请求访问进程内存。
    unsafe {
        while let Ok(h) = FindWindowExW(
            None,
            previous,
            windows::core::w!("Chrome_WidgetWin_1"),
            None,
        ) {
            previous = Some(h);
            if !IsWindowVisible(h).as_bool() || GetWindow(h, GW_OWNER).is_ok() {
                continue;
            }
            if let Ok(handle) = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                window_id(h),
            ) {
                let process = Process(handle);
                if process.matches(path) {
                    windows.push((h, process));
                }
            }
        }
    }
    windows
}

/// 重启只向目标主窗口发送正常关闭请求，等待用户保存的总时间有上限。
pub fn request_editor_close(path: &Path) -> std::result::Result<bool, String> {
    let windows = editor_windows(path);
    if windows.is_empty() {
        return Ok(false);
    }
    // 进程句柄保持到等待结束，窗口所属进程发生变化时绝不继续发消息。
    unsafe {
        for (h, process) in &windows {
            if WaitForSingleObject(process.0, 0) == WAIT_OBJECT_0 {
                continue;
            }
            if window_id(*h) != GetProcessId(process.0)
                || PostMessageW(Some(*h), WM_CLOSE, WPARAM(0), LPARAM(0)).is_err()
            {
                return Err("无法请求关闭客户端，请保存工作并手动退出。".into());
            }
        }
        let start = std::time::Instant::now();
        for (_, process) in windows {
            let remaining = 12_000u128.saturating_sub(start.elapsed().as_millis()) as u32;
            if WaitForSingleObject(process.0, remaining) != WAIT_OBJECT_0 {
                return Err("客户端仍在运行，请保存工作并完全退出后再启动。".into());
            }
        }
    }
    Ok(true)
}
impl Drop for Process {
    fn drop(&mut self) {
        // 仅关闭本模块通过 OpenProcess 取得的引用，绝不结束编辑器。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Scanner {
    process: Process,
    pid: u32,
    host: HWND,
    api: IUIAutomation,
    filter: IUIAutomationCondition,
    cache: IUIAutomationCacheRequest,
    _com: Apartment,
}

pub fn foreground() -> isize {
    // WebView2 可能把焦点交给渲染子窗口。GA_ROOT 不会越过独立浮窗回到其所有者。
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return 0;
        }
        GetAncestor(h, GA_ROOT).0 as isize
    }
}

fn window_id(h: HWND) -> u32 {
    let mut pid = 0;
    // 由系统填写标量，不保留指针。
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    pid
}

/// 显示助手自己的模型按钮，避免 WebView 获得焦点、打断用户输入。
pub fn show_button(id: isize, r: Rect) -> bool {
    let h = HWND(id as _);
    if window_id(h) != std::process::id() || r.width() <= 0 || r.height() <= 0 {
        return false;
    }
    // 只对调用方本进程的顶层窗口调整位置。
    unsafe {
        SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            r.left,
            r.top,
            r.width(),
            r.height(),
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
        )
        .is_ok()
    }
}

/// 窗口由 SetWindowPos 直接显示，Tao 的初始可见标记仍为隐藏。收起时也直接操作同一窗口。
pub fn hide_button(id: isize) {
    let h = HWND(id as _);
    if window_id(h) == std::process::id() {
        // ShowWindow 返回的是操作前是否可见。已经收起时无需重复处理。
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

fn bounds(h: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // 查询失败时不复用旧坐标。
    unsafe {
        GetWindowRect(h, &mut r).ok()?;
    }
    Some(r.into())
}

impl Scanner {
    pub fn attach(pid: u32, path: &Path) -> Option<Self> {
        if pid == 0 || !path.file_name()?.eq_ignore_ascii_case("Cursor.exe") {
            return None;
        }
        // 路径和 PID 必须匹配。保留句柄，防止新进程复用旧 PID。
        unsafe {
            let process = Process(
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
                .ok()?,
            );
            if !process.matches(path) {
                return None;
            }
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let com = Apartment;
            let api: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let (filter, cache) = Self::prepare(&api).ok()?;
            Some(Self {
                process,
                pid,
                host: HWND::default(),
                api,
                filter,
                cache,
                _com: com,
            })
        }
    }

    fn prepare(api: &IUIAutomation) -> Result<(IUIAutomationCondition, IUIAutomationCacheRequest)> {
        // 只向 UIA 请求固定按钮与会话面板。缓存几何属性，不读取聊天标题、正文和输入内容。
        unsafe {
            let cache = api.CreateCacheRequest()?;
            for prop in [
                UIA_BoundingRectanglePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_ClassNamePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                cache.AddProperty(prop)?;
            }
            let mut labels = Vec::new();
            for &name in FIXED.iter().chain(LOCAL) {
                labels.push(Some(api.CreatePropertyCondition(
                    UIA_NamePropertyId,
                    &VARIANT::from(name),
                )?));
            }
            labels.push(Some(api.CreatePropertyConditionEx(
                UIA_ClassNamePropertyId,
                &VARIANT::from(LOCKED),
                PropertyConditionFlags_MatchSubstring,
            )?));
            let kind = api.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )?;
            let buttons =
                api.CreateAndCondition(&kind, &api.CreateOrConditionFromNativeArray(&labels)?)?;
            let panes = api.CreatePropertyConditionEx(
                UIA_AutomationIdPropertyId,
                &VARIANT::from("chat-title-"),
                PropertyConditionFlags_MatchSubstring,
            )?;
            Ok((api.CreateOrCondition(&buttons, &panes)?, cache))
        }
    }

    pub fn alive(&self) -> bool {
        // 零超时检查，不等待外部进程退出。
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_TIMEOUT }
    }

    fn valid(&self, h: HWND) -> bool {
        if h.0.is_null() || window_id(h) != self.pid {
            return false;
        }
        let (mut class, mut title) = ([0u16; 64], [0u16; 96]);
        // 字符串缓冲区固定上限，拒绝其他浮窗和子窗口。
        unsafe {
            if !IsWindowVisible(h).as_bool()
                || IsIconic(h).as_bool()
                || !IsWindowEnabled(h).as_bool()
                || GetWindow(h, GW_OWNER).is_ok()
            {
                return false;
            }
            let n = GetClassNameW(h, &mut class);
            if String::from_utf16_lossy(&class[..n as usize]) != "Chrome_WidgetWin_1" {
                return false;
            }
            let n = GetWindowTextW(h, &mut title);
            let text = String::from_utf16_lossy(&title[..n as usize]);
            let text = text.trim();
            text == "Grok Build"
                || text.strip_prefix("Grok Build ").is_some_and(|v| {
                    (2..=4).contains(&v.split('.').count())
                        && v.split('.')
                            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                })
        }
    }

    fn controls(&self, h: HWND) -> Result<Vec<Control>> {
        // 结果数组与接口由 windows 绑定管理生命周期，任何读取失败均撤下菜单。
        unsafe {
            let items = self.api.ElementFromHandle(h)?.FindAllBuildCache(
                TreeScope_Descendants,
                &self.filter,
                &self.cache,
            )?;
            let count = items.Length()?;
            let mut controls = Vec::new();
            if !(0..=64).contains(&count) {
                return Ok(controls);
            }
            for i in 0..count {
                let item = items.GetElement(i)?;
                if item.CachedIsOffscreen()?.as_bool() || !item.CachedIsEnabled()?.as_bool() {
                    continue;
                }
                let id = item.CachedAutomationId()?.to_string();
                let panel = id.contains("chat-title-");
                let class = item.CachedClassName()?.to_string();
                let name = if panel || class.contains(LOCKED) {
                    String::new()
                } else {
                    item.CurrentName()?.to_string()
                };
                controls.push(Control {
                    id,
                    class,
                    name,
                    rect: item.CachedBoundingRectangle()?.into(),
                });
            }
            Ok(controls)
        }
    }

    fn inspect(&self, h: HWND) -> Option<Anchor> {
        if !self.valid(h) {
            return None;
        }
        let area = bounds(h)?;
        let controls = self.controls(h).ok()?;
        let (button, chat) = locate(area, &controls)?;
        if bounds(h)? != area || !self.alive() {
            return None;
        }
        // 同一物理窗口的 DPI 只用于决定菜单尺寸，不缩放 UIA 返回的物理坐标。
        let dpi = unsafe { GetDpiForWindow(h) };
        Some(Anchor {
            host: h.0 as isize,
            bounds: area,
            button,
            chat,
            dpi,
        })
    }

    /// 仅在已核对的宿主和助手面板间交接焦点，用户切到其他窗口后不抢回焦点。
    pub fn focus_picker(&self, popup: isize, open: bool) {
        let panel = HWND(popup as _);
        let (from, to) = if open {
            (self.host, panel)
        } else {
            (panel, self.host)
        };
        if self.alive()
            && self.valid(self.host)
            && window_id(panel) == std::process::id()
            && foreground() == from.0 as isize
        {
            // 系统拒绝时保留现有焦点，不强行激活窗口。
            unsafe {
                let _ = SetForegroundWindow(to);
            }
        }
    }

    pub fn current(&mut self, popup: isize) -> Option<Anchor> {
        // 从宿主点击助手按钮时，Windows 可能短暂没有前台窗口。
        // 只在切换中短等，不能把其他应用的前台窗口误认为已跟踪的宿主。
        let fg = settled_foreground();
        if fg == 0 {
            return None;
        }
        let host = if fg == popup {
            self.host
        } else {
            HWND(fg as _)
        };
        let result = self.inspect(host)?;
        // UIA 扫描可能跨越按钮点击。只接受同一个宿主与所属菜单间的焦点交接。
        let after = settled_foreground();
        if after == 0 || (after != result.host && after != popup) {
            return None;
        }
        self.host = host;
        Some(result)
    }
}

fn settled_foreground() -> isize {
    let mut fg = foreground();
    for _ in 0..5 {
        if fg != 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
        fg = foreground();
    }
    fg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn showing_and_hiding_a_native_picker_keeps_it_off_other_apps() {
        // 用屏幕外的不激活窗口复现桌面端从不可见状态反复显示和收起的路径。
        unsafe {
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows::core::w!("STATIC"),
                windows::core::w!("选模测试"),
                WS_POPUP,
                -30000,
                -30000,
                20,
                20,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let rect = Rect {
                left: -30000,
                top: -30000,
                right: -29816,
                bottom: -29974,
            };
            for _ in 0..2 {
                assert!(show_button(h.0 as isize, rect));
                assert!(IsWindowVisible(h).as_bool());
                hide_button(h.0 as isize);
                assert!(!IsWindowVisible(h).as_bool());
            }
            DestroyWindow(h).unwrap();
        }
    }

    #[test]
    #[ignore = "手动指定已经打开的 Grok Build 窗口，仅做只读控件定位"]
    fn inspect_installed_client() {
        let path = std::env::var("BYOK_VERIFY_GROK_PATH").unwrap();
        let pid = std::env::var("BYOK_VERIFY_GROK_PID")
            .unwrap()
            .parse()
            .unwrap();
        let hwnd: isize = std::env::var("BYOK_VERIFY_GROK_WINDOW")
            .unwrap()
            .parse()
            .unwrap();
        let mut dpi = 0;
        // 测试进程默认未声明 DPI 感知。与实际 Tauri 窗口使用相同的物理坐标。
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let scanner = Scanner::attach(pid, Path::new(&path)).unwrap();
        assert!(has_editor_window(Path::new(&path)));
        assert!(!has_editor_window(Path::new(
            r"C:\unused-test-only\Cursor.exe"
        )));
        for _ in 0..8 {
            if let Some(a) = scanner.inspect(HWND(hwnd as _)) {
                println!(
                    "兼容控件已找到，大小 {}×{}，新对话 {}，DPI {}",
                    a.button.width(),
                    a.button.height(),
                    a.chat.is_empty(),
                    a.dpi
                );
                dpi = a.dpi;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(350));
        }
        assert!(dpi > 0);
    }
}
