//! Starting a subagent with `Task`, and waiting for one that was detached.

use cursor_core::agentcore::lookup_subagent_model_override;
use cursor_core::modelchannel::is_meta_model_alias;
use cursor_proto::agent::v1 as agent;
use serde_json::Value;

use super::args::{self, Args};

const WAIT: u32 = 30_000;

/// Asks the subagent to report as it goes; without this the chat shows only a
/// run of tool calls.
const PROGRESS: &str = "请把工作过程中的可见进度写给用户：开始执行前先用1-2句话说明任务目标、检查范围和下一步；每完成一组关键检查后，用一句话总结当前发现和下一步；结束时给出简洁结论。不要输出隐藏思维链，只输出面向用户的工作摘要，然后再调用工具。";

/// What the conversation making the call contributes to it.
#[derive(Debug, Clone, Default)]
pub struct OpenContext {
    pub conversation_id: String,
    pub root_conversation_id: String,
    /// The parent's model, which a subagent inherits unless told otherwise.
    pub model_id: String,
    /// The workspace folder, handed to the subagent as its context.
    pub workspace: String,
    pub direct_meta_parent_child: bool,
    /// Per subagent type: `{"selection": "disabled" | "model" | "inherit",
    /// "model_id": "…"}`.
    pub model_overrides: Value,
    /// Models the user picked for subagents, best first.
    pub selected_models: Vec<agent::RequestedModel>,
    pub selected_model_details: Vec<agent::ModelDetails>,
}

/// Whether the access a `Task` asks for leaves the subagent read-only; `None`
/// if what it asks for does not add up.
pub(super) fn readonly(args: &Args) -> Option<bool> {
    let legacy = match ["readonly", "readOnly"]
        .into_iter()
        .find_map(|key| args.get(key))
    {
        Some(value) => Some(value.as_bool()?),
        None => None,
    };
    let kind = args::string(args, &["subagent_type", "subagentType"]).trim();
    if kind.is_empty() {
        return None;
    }
    let wanted = match args::string(args, &["access_mode", "accessMode"]).trim() {
        "" => {
            return Some(matches!(kind, "explore" | "longContextRead") || legacy == Some(true));
        }
        "inspect" => true,
        "act" if kind == "generalPurpose" => false,
        _ => return None,
    };
    legacy
        .is_none_or(|legacy| legacy == wanted)
        .then_some(wanted)
}

/// A model picked by its display name runs under its own identifier.
fn picked(selected: &str, details: &[agent::ModelDetails]) -> String {
    let selected = selected.trim();
    let found = details.iter().find(|detail| {
        selected == detail.model_id.trim() || selected == detail.display_model_id.trim()
    });
    match found.map(|detail| detail.model_id.trim()) {
        Some(id) if !id.is_empty() => id.into(),
        _ => selected.into(),
    }
}

/// The model the subagent runs on: the call's own choice, then what was set
/// for its type, then what the user picked, then the parent's.
fn model(args: &Args, context: &OpenContext, kind: &str) -> Result<String, String> {
    let parent = context.model_id.trim();
    let mut model = args::string(args, &["model", "model_id", "modelId"])
        .trim()
        .to_string();
    // "fast", "default" and "auto" mean the parent's model; left in place they
    // would resolve to whichever channel is configured first.
    if is_meta_model_alias(model.clone())? {
        model = parent.into();
    }
    let found = lookup_subagent_model_override(context.model_overrides.clone(), kind.to_string())?;
    if found[2] == true {
        let text = |key: &str| {
            found[0][key]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        match text("selection").as_str() {
            "disabled" => {
                return Err(format!(
                    "subagent type {kind:?} is disabled by model override"
                ));
            }
            "model" => model = text("model_id"),
            "inherit" => model = parent.into(),
            _ => {}
        }
    }
    if model.is_empty()
        && let Some(chosen) = context
            .selected_models
            .iter()
            .find(|chosen| !chosen.model_id.trim().is_empty())
    {
        model = picked(&chosen.model_id, &context.selected_model_details);
    }
    if model.is_empty() {
        model = parent.into();
    }
    Ok(model)
}

/// The instruction for a `Task` call.
pub(super) fn instruction(
    args: &Args,
    context: &OpenContext,
    tool_call_id: String,
) -> Result<agent::SubagentArgs, String> {
    let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
    let optional = |text: String| (!text.is_empty()).then_some(text);
    let flag = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(Value::as_bool))
            .filter(|&set| set)
    };

    let kind = text(&["subagent_type", "subagentType"]);
    if kind.is_empty() {
        return Err("task subagent_type is required".into());
    }
    let readonly = readonly(args).ok_or("invalid Task authorization")?;
    let model_id = model(args, context, &kind)?;

    let mut prompt = vec![PROGRESS.to_string()];
    for (label, key) in [("任务简述：", "description"), ("具体任务：", "prompt")] {
        let value = text(&[key]);
        if !value.is_empty() {
            prompt.push(format!("{label}{value}"));
        }
    }
    let parent = context.conversation_id.trim().to_string();
    let root = match context.root_conversation_id.trim() {
        "" => parent.clone(),
        root => root.into(),
    };
    let workspace = context.workspace.trim();
    let mode = if readonly {
        agent::TaskMode::Plan
    } else {
        agent::TaskMode::Agent
    };
    Ok(agent::SubagentArgs {
        tool_call_id,
        subagent_type: kind,
        model_id,
        prompt: prompt.join("\n\n"),
        readonly,
        resume_agent_id: optional(text(&["resume"])),
        run_in_background: flag(&["run_in_background", "runInBackground"]),
        parent_conversation_id: optional(parent),
        interrupt: flag(&["interrupt"]),
        mode: mode.into(),
        fork_agent_id: optional(text(&["fork_agent_id", "forkAgentId"])),
        root_parent_conversation_id: optional(root),
        selected_context: (!workspace.is_empty()).then(|| agent::SelectedContext {
            folders: vec![agent::SelectedFolder {
                path: workspace.into(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        direct_meta_parent_child_subagent: context.direct_meta_parent_child.then_some(true),
        environment: agent::SubagentExecutionEnvironment::Local.into(),
        ..Default::default()
    })
}

/// The instruction for waiting on a detached subagent.
pub(super) fn wait(args: &Args) -> Result<agent::SubagentAwaitArgs, String> {
    let agent_id = args::string(args, &["agent_id", "agentId", "task_id", "taskId"])
        .trim()
        .to_string();
    if agent_id.is_empty() {
        return Err("SubagentAwait agent_id is required".into());
    }
    let keys = ["timeout_ms", "timeoutMs", "block_until_ms", "blockUntilMs"];
    let timeout_ms = match args::int64(args, &keys)? {
        None => WAIT,
        Some(wait) => {
            u32::try_from(wait).map_err(|_| "SubagentAwait timeout_ms is out of range")?
        }
    };
    Ok(agent::SubagentAwaitArgs {
        agent_id,
        timeout_ms,
    })
}
