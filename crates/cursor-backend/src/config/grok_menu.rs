//! Grok Build 的会话选择只保存在内存。新对话页修改对应资料的默认值。
use super::{Config, ConfigManager};
use cursor_core::runtime::{AdapterEffort, GrokBuildChoice, GrokBuildMenu, GrokBuildModel};

const STALE: &str = "对话、选模方式或可用渠道已变更，请重新选择";

pub fn grok_menu(cfg: &Config) -> GrokBuildMenu {
    let r = &cfg.routing;
    let local = r.grok_build_profile == "local";
    let mut menu = GrokBuildMenu {
        enabled: r.mode == "local" && (local || r.grok_build_chat_picker),
        profile: r.grok_build_profile.clone(),
        default_id: if local {
            &r.grok_build_local_model_id
        } else {
            &r.grok_build_model_id
        }
        .clone(),
        default_effort: if local {
            &r.grok_build_local_effort
        } else {
            &r.grok_build_effort
        }
        .clone(),
        ..Default::default()
    };
    if !menu.enabled {
        return menu;
    }
    let limit = if r.policy.enabled {
        &r.policy.maximum_thinking_effort[..]
    } else {
        ""
    };
    for a in &cfg.model_adapters {
        if a.disabled
            || a.id.trim().is_empty()
            || (!a.source.is_empty() && a.source != "third_party")
        {
            continue;
        }
        let effort = AdapterEffort {
            adapter_type: a.kind.clone(),
            reasoning_effort: a.reasoning_effort.clone(),
            anthropic_thinking_effort: a.anthropic_thinking_effort.clone(),
            custom_thinking_efforts: a.custom_thinking_efforts.clone(),
            ..Default::default()
        }
        .for_grok_picker(limit);
        menu.models.push(GrokBuildModel {
            id: a.id.clone(),
            name: if a.display_name.trim().is_empty() {
                &a.model_id
            } else {
                &a.display_name
            }
            .clone(),
            model: a.model_id.clone(),
            group_name: a.group_name.clone(),
            effort: effort.default_thinking_effort(),
            efforts: effort.thinking_effort_values(),
        });
    }
    menu
}

impl ConfigManager {
    /// 在一次请求使用的配置快照中解析选择，不让首页的默认值覆盖当前会话。
    pub fn grok_override(&self, cfg: &Config, chat: &str) -> Option<GrokBuildChoice> {
        let route = &cfg.routing;
        if chat.is_empty()
            || route.mode != "local"
            || (route.grok_build_profile != "local" && !route.grok_build_chat_picker)
        {
            return None;
        }
        self.grok_chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(route.grok_build_profile.clone(), chat.to_owned()))
            .cloned()
    }

    pub fn grok_chat_menu(&self, cfg: &Config, chat: &str) -> GrokBuildMenu {
        let mut menu = grok_menu(cfg);
        if let Some(selected) = self.grok_override(cfg, chat) {
            menu.override_id = selected.id;
            menu.override_effort = selected.effort;
        }
        menu
    }

    pub fn choose_grok_model(
        &self,
        chat: &str,
        shown: &GrokBuildMenu,
        choice: GrokBuildChoice,
    ) -> Result<Option<Config>, String> {
        let guard = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = self.snapshot_locked().ok_or(STALE)?;
        if chat.len() > 512 || !shown.accepts(&choice) || *shown != self.grok_chat_menu(&cfg, chat)
        {
            return Err(STALE.into());
        }
        if !chat.is_empty() {
            let key = (shown.profile.clone(), chat.to_owned());
            let mut chats = self.grok_chats.lock().unwrap_or_else(|e| e.into_inner());
            if choice.id.is_empty() {
                chats.remove(&key);
            } else {
                if chats.len() >= 512 && !chats.contains_key(&key) {
                    return Err("选模会话已满，请先恢复其他对话的默认模型".into());
                }
                chats.insert(key, choice);
            }
            return Ok(None);
        }
        let r = &mut cfg.routing;
        if shown.profile == "local" {
            r.grok_build_local_auto = choice.id.is_empty();
            r.grok_build_local_model_id = choice.id;
            r.grok_build_local_effort = choice.effort;
        } else {
            r.grok_build_model_id = choice.id;
            r.grok_build_effort = choice.effort;
        }
        let saved = self.save_locked(&cfg).map_err(|e| e.to_string())?;
        drop(guard);
        self.notify(&saved);
        Ok(Some(saved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ModelAdapterConfig, default_config};

    fn configured() -> Config {
        let mut cfg = default_config();
        cfg.routing.grok_build_chat_picker = true;
        cfg.routing.grok_build_model_id = "one".into();
        for id in ["one", "two", "off", "official"] {
            cfg.model_adapters.push(ModelAdapterConfig {
                id: id.into(),
                kind: "openai".into(),
                source: if id == "official" {
                    "official"
                } else {
                    "third_party"
                }
                .into(),
                model_id: "same".into(),
                display_name: "同名".into(),
                group_name: id.into(),
                base_url: "http://127.0.0.1:31341/v1".into(),
                api_key: "test-only".into(),
                tooltip_data: "test".into(),
                disabled: id == "off",
                ..Default::default()
            });
        }
        cfg
    }

    #[test]
    fn conversation_choice_is_scoped_and_stale_menus_are_rejected() {
        let mut cfg = configured();
        let cm = ConfigManager::in_memory(cfg.clone());
        let before = cm.grok_chat_menu(&cfg, "A");
        assert_eq!(before.models.len(), 2);
        assert_eq!(before.current_id(), "one");
        let chosen = GrokBuildChoice {
            id: "two".into(),
            effort: "low".into(),
        };
        assert!(
            cm.choose_grok_model("A", &before, chosen.clone())
                .unwrap()
                .is_none()
        );
        let after = cm.grok_chat_menu(&cfg, "A");
        assert_eq!(after.current_choice(), chosen);
        assert_eq!(cm.grok_chat_menu(&cfg, "B").current_id(), "one");
        assert_eq!(cm.grok_chat_menu(&cfg, "").current_id(), "one");
        assert!(
            cm.choose_grok_model("A", &before, Default::default())
                .is_err()
        );
        cfg.routing.grok_build_chat_picker = false;
        assert!(!cm.grok_chat_menu(&cfg, "A").enabled);
        assert!(cm.grok_override(&cfg, "A").is_none());
        cfg.routing.grok_build_profile = "local".into();
        assert!(cm.grok_chat_menu(&cfg, "A").enabled);
        assert!(cm.grok_override(&cfg, "A").is_none());
        cfg.routing.mode = "upstream".into();
        assert!(!cm.grok_chat_menu(&cfg, "A").enabled);
        cm.choose_grok_model("A", &after, Default::default())
            .unwrap();
        assert_eq!(cm.grok_chat_menu(&cm.current(), "A").current_id(), "one");
    }

    #[test]
    fn new_chat_changes_only_the_active_default_and_validates_effort() {
        let mut cfg = configured();
        cfg.model_adapters.truncate(2);
        cfg.routing.grok_build_profile = "local".into();
        cfg.routing.policy.enabled = true;
        cfg.routing.policy.maximum_thinking_effort = "medium".into();
        let cm = ConfigManager::in_memory(cfg.clone());
        let menu = cm.grok_chat_menu(&cfg, "");
        assert!(
            cm.choose_grok_model(
                "",
                &menu,
                GrokBuildChoice {
                    id: "one".into(),
                    effort: "high".into()
                }
            )
            .is_err()
        );
        let saved = cm
            .choose_grok_model(
                "",
                &menu,
                GrokBuildChoice {
                    id: "two".into(),
                    effort: "low".into(),
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(saved.routing.grok_build_model_id, "one");
        assert_eq!(saved.routing.grok_build_local_model_id, "two");
        assert_eq!(saved.routing.grok_build_local_effort, "low");
        assert!(cm.choose_grok_model("", &menu, Default::default()).is_err());
    }
}
