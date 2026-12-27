//! The prompt a conversation is compiled into (Go `DefaultPromptCompiler`
//! and `DefaultToolCatalog`): the system prompt of its mode, the tools the
//! mode offers, the replayed history, and how much of it is stable.

use cursor_proto::agent::v1::AgentMode;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::delegated_prepare::{Compiled, Compiler};
use crate::delegated_tools::descriptor_name;
use crate::history::{ConversationFile, HistoryEntry};
use crate::mcp_routing::append_provider_tools;
use crate::model::go_json;
use crate::model::types::Message;
use crate::replay_projection::project_prompt_replay;
use crate::tool_catalog::is_allowed_in_mode;

const READONLY_SHELL: &str = "Restricted read-only Shell for inspect subagents. Server-enforced whitelist: a single simple command only (no pipes, redirection, variables, or command substitution; double or single quotes around arguments such as paths with spaces are allowed), working_directory must stay inside the workspace, and only a short foreground window is allowed (no backgrounding). Allowed commands: read-only git evidence (status/diff/log/show/blame/rev-parse/merge-base/ls-tree/ls-files/grep/describe/shortlog/cherry/count-objects, stash list, reflog show, plus flag-only tag/branch/remote listings; --no-pager --no-optional-locks are injected automatically), process/port queries (tasklist, netstat, ps, ss, lsof), and file hashing (sha256sum/sha1sum/md5sum/shasum, certutil -hashfile). Anything else is rejected before dispatch; do not attempt network access, builds, tests, script interpreters, or writes. Independent read-only checks should be issued as multiple Shell calls batched in the same reply.";

fn mode_name(mode: AgentMode) -> &'static str {
    mode.as_str_name()
}

/// The prompt asset directory of a mode, or of a child conversation.
fn asset_mode(mode: AgentMode, subagent_type: &str, child: &'static str) -> Result<Value, String> {
    if !subagent_type.trim().is_empty() {
        return Ok(Value::String(child.into()));
    }
    let name = match mode {
        AgentMode::Agent => "agent",
        AgentMode::Ask => "ask",
        AgentMode::Plan => "plan",
        AgentMode::Debug => "debug",
        AgentMode::Multitask => "multitask",
        other => {
            return Err(format!(
                "unsupported prompt asset mode: {}",
                mode_name(other)
            ));
        }
    };
    Ok(Value::String(name.into()))
}

/// The tools a mode offers, as JSON texts, and their names.
pub fn load_tools(
    mode: AgentMode,
    subagent_type: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let asset = asset_mode(mode, subagent_type, "agent")?;
    let bytes = cursor_core::prompt::read_tools(asset)?;
    let text = String::from_utf8(bytes.iter().map(|byte| *byte as u8).collect())
        .map_err(|error| error.to_string())?;
    let items: Vec<Box<RawValue>> = serde_json::from_str(&text)
        .map_err(|error| format!("decode tools asset failed: {error}"))?;
    let mut tools = Vec::with_capacity(items.len());
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        let name = descriptor_name(item.get())?;
        if !is_allowed_in_mode(mode, subagent_type, &name) {
            continue;
        }
        // 内置 JSON 在不同机器可能被 Git 转为 CRLF。只规范静态描述，保留动态工具原文。
        let mut text = item.get().replace("\r\n", "\n");
        if name == "Shell" && !subagent_type.trim().is_empty() && mode == AgentMode::Plan {
            text = readonly_shell(&text)?;
        }
        tools.push(text);
        names.push(name);
    }
    Ok((tools, names))
}

fn readonly_shell(item: &str) -> Result<String, String> {
    let mut tool: Value = serde_json::from_str(item)
        .map_err(|error| format!("decode Shell tool descriptor: {error}"))?;
    let function = tool
        .get_mut("function")
        .and_then(Value::as_object_mut)
        .ok_or("Shell tool descriptor function is missing")?;
    function.insert("description".into(), READONLY_SHELL.into());
    const DROPPED: [&str; 3] = ["notify_on_output", "profile", "required_permissions"];
    if let Some(parameters) = function
        .get_mut("parameters")
        .and_then(Value::as_object_mut)
    {
        if let Some(properties) = parameters
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            for field in DROPPED {
                properties.remove(field);
            }
        }
        if let Some(required) = parameters.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|field| !field.as_str().is_some_and(|name| DROPPED.contains(&name)));
        }
    }
    Ok(go_json::encode(&tool))
}

/// The system prompt of a mode, with the descriptive headings of the asset
/// taken out and the model's name filled in.
pub fn system_prompt(
    mode: AgentMode,
    subagent_type: &str,
    model_name: &str,
) -> Result<String, String> {
    let asset = asset_mode(mode, subagent_type, "subagent")?;
    let text = cursor_core::prompt::read_prompt(asset)?;
    // lines 同时识别 LF 与 CRLF，避免检出格式改变模型前缀及缓存键。
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !matches!(line.trim(), "# 通用系统提示词" | "# 模式静态补充" | "---"))
        .collect();
    cursor_core::prompt::render_prompt_template(
        kept.join("\n").trim().to_owned(),
        model_name.to_owned(),
    )
}

fn stable_replay_count(
    conversation: &ConversationFile,
    replay_len: usize,
    today: &str,
) -> Result<usize, String> {
    if replay_len == 0 {
        return Ok(0);
    }
    let mut current = conversation.current_turn_seq;
    if current <= 0 {
        current = conversation.next_turn_seq - 1;
    }
    let mut stable = 0;
    if current > 0 {
        let mut earlier = conversation.clone();
        earlier.entries = conversation
            .entries
            .iter()
            .filter(|entry: &&HistoryEntry| !(entry.turn_seq > 0 && entry.turn_seq >= current))
            .cloned()
            .collect();
        stable = project_prompt_replay(&earlier, today)?.len();
    }
    let request_id = conversation.current_request_id.trim();
    if let Some(prefix) = &conversation.latest_request_prefix
        && !request_id.is_empty()
        && prefix.request_id.trim() == request_id
        && prefix.replay_message_count > stable as i64
    {
        stable = prefix.replay_message_count as usize;
    }
    Ok(stable.min(replay_len))
}

/// Extra system prompt sections the caller has: shared rules, activated
/// skills, a custom prompt.
#[derive(Clone, Debug, Default)]
pub struct Sections {
    pub shared_rules: String,
    pub skills: String,
    pub custom: String,
}

/// Compiles a conversation with the assets built into the program.
pub struct DefaultCompiler {
    /// The date the request context tells the model.
    pub today: String,
    pub sections: Sections,
}

impl Compiler for DefaultCompiler {
    fn compile(
        &self,
        conversation: &ConversationFile,
        mode: AgentMode,
        _latest_user_text: &str,
        model_name: &str,
    ) -> Result<Compiled, String> {
        if !matches!(
            mode,
            AgentMode::Agent
                | AgentMode::Ask
                | AgentMode::Plan
                | AgentMode::Debug
                | AgentMode::Multitask
        ) {
            return Err(format!("unsupported active mode: {}", mode_name(mode)));
        }
        let subagent = conversation.subagent_type_name.as_str();
        let system = system_prompt(mode, subagent, model_name)?;
        let (tools, _) = load_tools(mode, subagent)?;
        let (tools, _) = append_provider_tools(&tools, conversation)?;
        let replay = project_prompt_replay(conversation, &self.today)?;
        let mut parts = vec![system];
        if mode != AgentMode::Debug {
            parts.push(self.sections.shared_rules.clone());
            parts.push(self.sections.skills.clone());
        }
        parts.push(self.sections.custom.clone());
        let parts: Vec<String> = parts
            .into_iter()
            .map(|part| part.trim().to_owned())
            .filter(|part| !part.is_empty())
            .collect();
        let system = parts.join("\n\n").trim().to_owned();
        let mut messages: Vec<Message> = Vec::with_capacity(replay.len() + 1);
        if !system.is_empty() {
            messages.push(Message {
                role: "system".into(),
                content: system,
                ..Message::default()
            });
        }
        let stable = stable_replay_count(conversation, replay.len(), &self.today)?;
        messages.extend(replay);
        Ok(Compiled {
            messages,
            tools,
            stable_message_count: stable,
        })
    }
}
