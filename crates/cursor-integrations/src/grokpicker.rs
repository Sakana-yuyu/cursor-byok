//! Grok Build chat model picker menu & anchor state (Go `internal/grokpicker`).

use cursor_backend::config::{Config, grok_menu};
use cursor_core::runtime::{GrokBuildChoice, GrokBuildMenu, thinking_effort_display_name};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerMenuItem {
    pub id: String,
    pub display_name: String,
    pub model_id: String,
    pub provider: String,
    pub efforts: Vec<String>,
    pub selected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerPanelState {
    pub enabled: bool,
    pub mode: String,
    pub profile: String,
    pub selected_model_id: String,
    pub selected_effort: String,
    pub items: Vec<PickerMenuItem>,
}

/// Builds the picker panel menu from the current user configuration.
pub fn build_panel_state(cfg: &Config) -> PickerPanelState {
    let menu = grok_menu(cfg);
    let items = menu
        .models
        .iter()
        .map(|a| PickerMenuItem {
            id: a.id.clone(),
            display_name: a.name.clone(),
            model_id: a.model.clone(),
            provider: cfg
                .model_adapters
                .iter()
                .find(|m| m.id == a.id)
                .map(|m| m.kind.clone())
                .unwrap_or_default(),
            efforts: a.efforts.clone(),
            selected: a.id == menu.default_id,
        })
        .collect();

    PickerPanelState {
        enabled: menu.enabled,
        mode: cfg.routing.grok_build_mode.clone(),
        profile: cfg.routing.grok_build_profile.clone(),
        selected_model_id: menu.default_id,
        selected_effort: menu.default_effort,
        items,
    }
}

// 两个桌面端使用同一个 Vue 选模面板。只给界面发送显示值，不传密钥、接口或会话标识。
fn line(value: &str) -> String {
    value
        .split(|c: char| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(96)
        .collect()
}

pub fn panel_data(menu: &GrokBuildMenu, chat: bool) -> Value {
    let current = menu.current_choice();
    let auto = menu.override_id.is_empty() && (chat || menu.default_id.is_empty());
    let mut index = -2;
    let mut default_name = String::new();
    let models: Vec<_> = menu
        .models
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mut name = line(&m.name);
            let model = line(&m.model);
            let group = line(&m.group_name);
            let detail = [&group, &model]
                .iter()
                .filter_map(|s| (!s.is_empty() && **s != name).then_some(s.as_str()))
                .collect::<Vec<_>>()
                .join(" · ");
            if menu
                .models
                .iter()
                .filter(|a| a.name == m.name)
                .nth(1)
                .is_some()
            {
                let suffix = if group.is_empty() { &model } else { &group };
                if !suffix.is_empty() {
                    name.push_str(" · ");
                    name.push_str(suffix);
                }
            }
            let mut effort = &m.effort;
            if m.id == current.id {
                if auto {
                    index = -1;
                    default_name = name.clone();
                } else {
                    index = i as i32;
                    if !current.effort.is_empty() {
                        effort = &current.effort;
                    }
                }
            }
            json!({"name":name, "detail":detail, "effort":thinking_effort_display_name(effort),
            "levels":m.efforts.iter().map(|e|thinking_effort_display_name(e)).collect::<Vec<_>>()})
        })
        .collect();
    json!({"current":index,"defaultName":default_name,"chat":chat,"models":models})
}

pub fn panel_choice(menu: &GrokBuildMenu, action: &Value) -> Option<GrokBuildChoice> {
    let kind = action["kind"].as_str()?;
    if kind == "auto" {
        return Some(GrokBuildChoice::default());
    }
    let index = usize::try_from(action["index"].as_u64()?).ok()?;
    let model = menu.models.get(index)?;
    let effort = match kind {
        "model" if model.id == menu.current_id() => menu.current_choice().effort,
        "model" => String::new(),
        "level" if model.id == menu.current_id() => model
            .efforts
            .get(usize::try_from(action["level"].as_u64()?).ok()?)?
            .clone(),
        _ => return None,
    };
    let choice = GrokBuildChoice {
        id: model.id.clone(),
        effort,
    };
    menu.accepts(&choice).then_some(choice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cursor_core::runtime::GrokBuildModel;

    #[test]
    fn labels_do_not_identify_channels_and_stale_levels_are_ignored() {
        let menu = GrokBuildMenu {
            enabled: true,
            models: ["A", "B"]
                .map(|group| GrokBuildModel {
                    id: format!("internal-{group}"),
                    name: "同名".into(),
                    model: "m".into(),
                    group_name: group.into(),
                    efforts: vec!["low".into()],
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        let data = panel_data(&menu, false);
        assert_eq!(data["models"][1]["name"], "同名 · B");
        assert_eq!(data["current"], -1);
        assert!(!data.to_string().contains("internal-"));
        assert_eq!(
            panel_choice(&menu, &json!({"kind":"model","index":1}))
                .unwrap()
                .id,
            "internal-B"
        );
        for action in [
            json!({"kind":"model","index":-1}),
            json!({"kind":"level","index":1,"level":0}),
            json!({"kind":"level","index":0,"level":55}),
        ] {
            assert!(panel_choice(&menu, &action).is_none());
        }
    }
}
