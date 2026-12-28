//! 只读定位本次启动的 Grok Build 本地输入框。菜单、会话和服务状态由助手持有。
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg(any(windows, test))]

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::{
    Scanner, foreground, has_editor_window, hide_button, request_editor_close, show_button,
};

const LOCKED: &str = "ui-model-picker__trigger--locked";
const PANE: &str = "tabpanel-chat-title-";
const TAB: &str = "tab-chat-title-";
const FIXED: &[&str] = &[
    "Grok 4.7",
    "Cursor Grok 4.6 Medium",
    "Composer 2.5 Fast",
    "Composer 2.5",
];
const LOCAL: &[&str] = &[
    "这台电脑 环境",
    "这台电脑，选择环境",
    "This PC environment",
    "This PC, select environment",
    "This Computer environment",
    "This Computer, select environment",
    "環境：このPC",
    "このPC、環境を選択",
    "Umgebung Dieser PC",
    "Dieser PC, Umgebung auswählen",
    "Entorno: Este PC",
    "Este PC, seleccionar entorno",
    "Environnement Ce PC",
    "Ce PC, sélectionner un environnement",
    "이 PC 환경",
    "이 PC, 환경 선택",
    "Ambiente Este PC",
    "Este PC, selecionar ambiente",
    "Miljön Den här datorn",
    "Den här datorn, välj miljö",
];

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }
    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
    fn contains(self, b: Rect) -> bool {
        self.left <= b.left && self.top <= b.top && self.right >= b.right && self.bottom >= b.bottom
    }
    fn visible_in(self, b: Rect) -> bool {
        self.width() > 0
            && self.height() > 0
            && self.left < b.right
            && self.right > b.left
            && self.top < b.bottom
            && self.bottom > b.top
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Anchor {
    pub host: isize,
    pub bounds: Rect,
    pub button: Rect,
    pub chat: String,
    pub dpi: u32,
}

#[derive(Clone, Default)]
struct Control {
    id: String,
    class: String,
    name: String,
    rect: Rect,
}

fn has(list: &[&str], name: &str) -> bool {
    list.iter().any(|label| name.eq_ignore_ascii_case(label))
}

fn chat_uuid(id: &str) -> Option<String> {
    let start = id.len().checked_sub(36)?;
    if !id.get(..start)?.ends_with('-') {
        return None;
    }
    let suffix = id.get(start..)?;
    suffix
        .bytes()
        .enumerate()
        .all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
        .then(|| suffix.to_ascii_lowercase())
}

// 多个模型按钮、无法确认活动标签或远程环境时一律不显示，避免在别的会话中选模。
fn locate(window: Rect, controls: &[Control]) -> Option<(Rect, String)> {
    let mut pane = None;
    let mut tabs = Vec::new();
    let mut button = None;
    let mut environment = None;
    for c in controls.iter().filter(|c| c.rect.visible_in(window)) {
        if let Some(id) = c.id.strip_prefix(PANE) {
            if pane.replace(id).is_some() {
                return None;
            }
        } else if let Some(id) = c.id.strip_prefix(TAB) {
            tabs.push(id);
        } else if c.class.split_whitespace().any(|s| s == LOCKED)
            || (!c.class.contains("ui-model-picker__trigger")
                && c.id.starts_with("base-ui-")
                && has(FIXED, &c.name))
        {
            if !window.contains(c.rect) || button.replace(c.rect).is_some() {
                return None;
            }
        } else if has(LOCAL, &c.name) && environment.replace(c.rect).is_some() {
            return None;
        }
    }
    let (b, env) = (button?, environment?);
    let h = b.height();
    if !(16..=115).contains(&h) || !(2 * h..=16 * h).contains(&b.width()) || env.left >= b.right {
        return None;
    }
    let active = match (pane, tabs.as_slice()) {
        (Some(id), tabs) if tabs.is_empty() || tabs.contains(&id) => Some(id),
        (None, [id]) => Some(*id),
        (None, []) => None,
        _ => return None,
    };
    let draft = active.is_none_or(|s| s.ends_with("-new-agent") || s == "new-agent");
    let gap = b.top.saturating_sub(env.bottom);
    let below = (-h / 3..=2 * h).contains(&env.top.saturating_sub(b.bottom));
    let above = draft && (h..=6 * h).contains(&gap) && b.left.saturating_sub(env.right) <= 18 * h;
    if !above && !below {
        return None;
    }
    let chat = if draft {
        String::new()
    } else {
        chat_uuid(active?)?
    };
    Some((b, chat))
}

impl Anchor {
    // 使用宿主窗口内的物理像素，允许副屏坐标为负。空间不足时由前端切换单列。
    pub fn popup(&self) -> (Rect, bool, bool) {
        let scale = |n: i32| (n * self.dpi.clamp(72, 480) as i32 + 48) / 96;
        let margin = scale(6);
        let b = self.button;
        let area = self.bounds;
        let width = scale(496).min((area.width() - 2 * margin).max(1));
        let above = b.top - area.top > area.bottom - b.bottom;
        let leftward = b.right - area.left > area.right - b.left;
        let left = (if leftward { b.right - width } else { b.left })
            .min(area.right - width - margin)
            .max(area.left + margin);
        let avail = if above {
            b.top - area.top
        } else {
            area.bottom - b.bottom
        };
        let height = scale(362).min((avail - 2 * margin).max(1));
        let top = if above {
            b.top - margin - height
        } else {
            b.bottom + margin
        };
        (
            Rect {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            above,
            leftward,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOST: Rect = Rect {
        left: -1793,
        top: 94,
        right: -490,
        bottom: 909,
    };
    fn controls() -> Vec<Control> {
        vec![
            Control {
                name: "这台电脑，选择环境".into(),
                rect: Rect {
                    left: -1054,
                    top: 374,
                    right: -949,
                    bottom: 398,
                },
                ..Default::default()
            },
            Control {
                id: "base-ui-x".into(),
                class: format!("ui-model-picker__trigger {LOCKED}"),
                rect: Rect {
                    left: -934,
                    top: 480,
                    right: -751,
                    bottom: 504,
                },
                ..Default::default()
            },
        ]
    }

    #[test]
    fn live_3364_draft_on_left_monitor() {
        let mut c = controls();
        let (button, chat) = locate(HOST, &c).unwrap();
        assert_eq!(chat, "");
        for dpi in [96, 144, 192] {
            let pos = Anchor {
                host: 1,
                bounds: HOST,
                button,
                chat: chat.clone(),
                dpi,
            }
            .popup()
            .0;
            assert!(HOST.contains(pos) && !pos.visible_in(button));
        }
        c[1].class = "ui-model-picker__trigger".into();
        c[1].name = "Grok 4.7".into();
        assert!(locate(HOST, &c).is_none());
        let mut c = controls();
        c.push(c[1].clone());
        assert!(locate(HOST, &c).is_none());
        c.pop();
        c[0].name = "Cloud".into();
        assert!(locate(HOST, &c).is_none());
    }

    #[test]
    fn requires_one_unambiguous_active_chat() {
        let mut c = controls();
        c[0].rect.top = 511;
        c[0].rect.bottom = 539;
        let id = "941d3f1f-7726-4ea3-93ff-c0fe7ce45411";
        c.push(Control {
            id: format!("{TAB}one-{id}"),
            rect: HOST,
            ..Default::default()
        });
        assert_eq!(locate(HOST, &c).unwrap().1, id);
        c.push(Control {
            id: format!("{TAB}two-new-agent"),
            rect: HOST,
            ..Default::default()
        });
        assert!(locate(HOST, &c).is_none());
        c.push(Control {
            id: format!("{PANE}one-{id}"),
            rect: HOST,
            ..Default::default()
        });
        assert_eq!(locate(HOST, &c).unwrap().1, id);
        c.last_mut().unwrap().id = format!("{PANE}other-{id}");
        assert!(locate(HOST, &c).is_none());
    }
}
