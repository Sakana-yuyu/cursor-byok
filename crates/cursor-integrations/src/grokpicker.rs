//! Grok Build chat model picker menu & anchor state (Go `internal/grokpicker`).

use cursor_backend::config::Config;
use serde::{Deserialize, Serialize};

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
    let selected_id = if cfg.routing.grok_build_profile == "local" {
        cfg.routing.grok_build_local_model_id.trim()
    } else {
        cfg.routing.grok_build_model_id.trim()
    };
    let selected_effort = if cfg.routing.grok_build_profile == "local" {
        cfg.routing.grok_build_local_effort.trim()
    } else {
        cfg.routing.grok_build_effort.trim()
    };

    let items = cfg
        .model_adapters
        .iter()
        .filter(|a| !a.disabled)
        .map(|a| {
            let mut efforts = a.custom_thinking_efforts.clone();
            if efforts.is_empty() && !a.reasoning_effort.trim().is_empty() {
                efforts.push(a.reasoning_effort.trim().to_string());
            }
            PickerMenuItem {
                id: a.id.clone(),
                display_name: if a.display_name.trim().is_empty() {
                    a.model_id.clone()
                } else {
                    a.display_name.clone()
                },
                model_id: a.model_id.clone(),
                provider: a.kind.clone(),
                efforts,
                selected: !selected_id.is_empty() && a.id.eq_ignore_ascii_case(selected_id),
            }
        })
        .collect();

    PickerPanelState {
        enabled: cfg.routing.grok_build_chat_picker,
        mode: cfg.routing.grok_build_mode.clone(),
        profile: cfg.routing.grok_build_profile.clone(),
        selected_model_id: selected_id.to_string(),
        selected_effort: selected_effort.to_string(),
        items,
    }
}
