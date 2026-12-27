//! The reminders put in front of the model each turn (Go `reminders.go`):
//! what the active mode asks of it, what the latest request is about, and
//! how to edit a file it just edited. The pure parts only.

use cursor_proto::agent::v1::AgentMode;
use serde_json::Value;

use crate::go_decode::members;
use crate::go_fmt::quoted;
use crate::model::types::Message;
use crate::shell_circuit::lower;
use crate::skill_store::go_lower;

/// A hint on how to answer, from what the latest request is about.
pub fn latest_user_intent_text(latest_user_text: &str) -> &'static str {
    let normalized = go_lower(latest_user_text.trim());
    if normalized.contains("review")
        || latest_user_text.contains("评审")
        || latest_user_text.contains("审查")
    {
        "When reviewing code, focus on bugs, regressions, behavioral risks, and missing tests."
    } else if normalized.contains("plan") || latest_user_text.contains("计划") {
        "Prefer clear staged plans with concrete checkpoints."
    } else {
        ""
    }
}

/// The message that restates the latest request.
pub fn current_user_request_text(latest_user_text: &str) -> String {
    format!(
        "<current_user_request>\n{}\n</current_user_request>\n\nHandle this request. Use any latest tool results as evidence when present, and provide the requested answer once you have enough information. Treat surrounding system reminders as constraints, not as the user's task.",
        latest_user_text.trim()
    )
    .trim()
    .to_owned()
}

/// `content` inside a system-reminder tag, unless it already is.
pub fn wrap_system_reminder(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("<system_reminder>") && trimmed.ends_with("</system_reminder>") {
        return trimmed.to_owned();
    }
    format!("<system_reminder>\n{trimmed}\n</system_reminder>")
}

pub fn subagent_contract_text() -> String {
    [
        "The turn that contains this reminder runs inside a subagent child conversation. Work as an investigator for the parent agent, not as the final user-facing assistant.",
        "Follow the parent task's requested output format and level of detail. If it requests a structured report, evidence links, file lists, or other detailed deliverables, return them in full rather than replacing them with a status summary.",
        "This deliverable requirement supersedes any earlier generic instruction to return only a short or concise result.",
        "Return the complete deliverable to the parent agent. When the parent task does not specify an output format, lead with the conclusion and include the evidence needed for the parent to verify and synthesize the result.",
        "Use the available agent tools when they materially improve correctness or efficiency. Do not ask the user questions. If required information is missing, report the gap to the parent agent instead of asking the user directly.",
    ]
    .join("\n\n")
}

pub fn current_mode_contract_text(mode: AgentMode, child_subagent: bool) -> &'static str {
    if child_subagent {
        return "For the turn that contains this reminder, the active mode is a subagent child conversation. Use the available agent tools, but do not call AskQuestion. Return the complete requested deliverable to the parent agent, preserving any explicit structure and evidence requirements from the parent task.";
    }
    match mode {
        AgentMode::Plan => {
            "For the turn that contains this reminder, the active mode is plan. Do not modify files or system state. Use CreatePlan when the plan is ready or needs updating."
        }
        AgentMode::Ask => {
            "For the turn that contains this reminder, the active mode is ask. Prefer a direct answer. Use tools only when they materially improve accuracy, and do not call CreatePlan."
        }
        AgentMode::Debug => {
            "For the turn that contains this reminder, the active mode is debug. Follow the Debug Mode workflow from the static debug prompt: inspect or reproduce before editing, keep 3-5 concrete hypotheses, use the injected debug session log path when temporary instrumentation is useful, and verify with runtime evidence. Do not call CreatePlan or SwitchMode."
        }
        AgentMode::Multitask => {
            "For the turn that contains this reminder, the active mode is multitask. Act as the foreground coordinator: delegate most non-trivial work to a coherent worker with Task, avoid duplicating delegated work in the foreground, and do not wait just for a worker to finish."
        }
        _ => {
            "For the turn that contains this reminder, the active mode is agent. CreatePlan is not available in this mode; do not call CreatePlan. If the user explicitly asks to create or revise a plan, call SwitchMode to return to plan mode first. If there is an accepted or current plan, execute or continue the implementation using the available agent-mode tools."
        }
    }
}

/// The standing reminders of a top-level, non-debug mode.
pub fn system_parts(mode: AgentMode, has_current_plan: bool) -> Vec<&'static str> {
    let mut parts = vec![
        "If multiple <current_plan> or <todo_list> blocks appear in the conversation, treat the last block of each type as the current source of truth.",
    ];
    match mode {
        AgentMode::Ask => {
            parts.push(
                "You are in ask mode. Prefer direct answers and only use tools when they are necessary to answer accurately.",
            );
            parts.push(
                "Lead with the conclusion, keep the response concise, and avoid unsolicited example code or long bullet lists.",
            );
        }
        AgentMode::Plan => {
            parts.push(
                "You are currently working in plan mode for the user. Prioritize investigation, decomposition, tradeoff analysis, and producing or refining a concrete plan.",
            );
            parts.push(
                "Do not directly modify files in plan mode. Avoid direct file-editing tools such as Write, Delete, and PatchEdit.",
            );
            parts.push(
                "For non-trivial plan-mode work, first do a quick reconnaissance yourself, then launch 2-4 parallel Task subagents with subagent_type=\"explore\" to investigate distinct angles before CreatePlan. Avoid using exactly one subagent for broad tasks: either handle narrow tasks directly, or split broad tasks into multiple independent investigations. Synthesize the subagent results yourself; do not delegate the final plan.",
            );
            parts.push(
                "For narrow, well-scoped tasks, you can investigate directly and then create a lean plan with only the essential stages, tradeoffs, and next steps.",
            );
            if has_current_plan {
                parts.push(
                    "A current plan already exists. Treat short follow-up requests as modifications to that current plan unless the user explicitly asks for a separate new plan. When calling CreatePlan for an existing plan, send the complete revised plan, preserve relevant existing content, incorporate the user's requested changes, and omit the name field. The CreatePlan name field is only allowed on the first CreatePlan call; never use a later name to rename or create a separate plan.",
                );
            }
        }
        AgentMode::Multitask => {
            parts.push(
                "You are in multitask mode. Act as a coordinator: for most non-trivial requests, delegate one coherent worker task with Task instead of doing the same investigation or implementation in the foreground.",
            );
            parts.push(
                "After delegating the only coherent worker task for a request, do not continue the same work in the foreground. Only do distinct coordination work, answer a new independent question, or synthesize after multiple workers return.",
            );
            parts.push(
                "Do not wait, sleep, or poll just for a running worker to complete. End the response unless there is separate useful coordination to do.",
            );
            parts.push(
                "Do not over-decompose small or medium tasks into many sibling workers. Use multiple sibling workers only for clearly independent top-level workstreams.",
            );
        }
        _ => {
            parts.push(
                "You are in agent mode. Use the available tools when they materially improve correctness or efficiency.",
            );
            parts.push(
                "When reporting progress or completion, lead with the result, mention only key changes or verification, and avoid long recaps, exhaustive lists, or unsolicited example code.",
            );
        }
    }
    parts
}

/// A session name cut down to letters, digits, `-` and `_`.
pub fn normalize_debug_session_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let mapped: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    mapped.trim_matches('-').to_owned()
}

/// The first of the conversation's ids that leaves a usable name.
pub fn debug_session_id(request_id: &str, loop_id: &str, conversation_id: &str) -> String {
    [request_id, loop_id, conversation_id]
        .into_iter()
        .map(normalize_debug_session_id)
        .find(|id| !id.is_empty())
        .unwrap_or_default()
}

pub fn debug_server_endpoint(session_id: &str) -> String {
    let id = session_id.trim();
    format!(
        "http://127.0.0.1:7337/ingest/{}",
        if id.is_empty() { "debug" } else { id }
    )
}

/// Go `debugLogPath`: `<cwd>/.cursor/debug-<session>.log`, falling back to
/// the relative path when the working directory cannot be read.
pub fn debug_log_path(session_id: &str) -> String {
    let id = session_id.trim();
    let filename = format!("debug-{}.log", if id.is_empty() { "debug" } else { id });
    match std::env::current_dir() {
        Ok(cwd) if !cwd.as_os_str().is_empty() => cwd
            .join(".cursor")
            .join(filename)
            .to_string_lossy()
            .into_owned(),
        _ => std::path::Path::new(".cursor")
            .join(filename)
            .to_string_lossy()
            .into_owned(),
    }
}

/// Go `hasPreviousPromptContextSource`: the conversation already carries a
/// prompt-context entry of this source.
pub fn has_previous_prompt_context_source(
    entries: &[crate::history::HistoryEntry],
    source: &str,
) -> bool {
    let needle = source.trim();
    if needle.is_empty() {
        return false;
    }
    entries
        .iter()
        .filter(|entry| entry.kind.trim() == "prompt_context")
        .filter_map(|entry| entry.payload.as_deref())
        .filter_map(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
        .any(|payload| {
            payload["source"]
                .as_str()
                .map(str::trim)
                .is_some_and(|source| source == needle)
        })
}

/// Go `debugModePromptReminders`: the debug asset — initial while the
/// conversation has not seen one, continuing after — with the session
/// placeholders filled. No attention reminders trail it, unlike the other
/// modes; an empty rendered content is no reminder at all.
pub fn debug_mode_reminders(conversation: &crate::history::ConversationFile) -> Reminders {
    let initial = !has_previous_prompt_context_source(&conversation.entries, "debug_mode_reminder");
    let template = cursor_core::prompt::must_read_debug_system_reminder(initial)
        .expect("the embedded debug reminder asset");
    let session_id = debug_session_id(
        &conversation.current_request_id,
        &conversation.current_loop_id,
        &conversation.conversation_id,
    );
    let session = if session_id.is_empty() {
        "debug"
    } else {
        session_id.as_str()
    };
    let content = render_debug_system_reminder(&template, session, &debug_log_path(session));
    let content = content.trim();
    if content.is_empty() {
        return Reminders::default();
    }
    Reminders {
        system_parts: Vec::new(),
        contexts: vec![Context {
            source: "debug_mode_reminder",
            content: content.to_owned(),
        }],
    }
}

/// The debug reminder with its placeholders filled in.
pub fn render_debug_system_reminder(template: &str, session_id: &str, log_path: &str) -> String {
    let session = if session_id.trim().is_empty() {
        "debug"
    } else {
        session_id
    };
    template
        .trim()
        .replace("{{DEBUG_SERVER_ENDPOINT}}", &debug_server_endpoint(session))
        .replace("{{DEBUG_LOG_PATH}}", log_path)
        .replace("{{DEBUG_SESSION_ID}}", session)
}

fn is_edit_tool(name: &str) -> bool {
    matches!(
        name.trim(),
        "Write" | "PatchEdit" | "PatchEditLines" | "PatchEditSpan"
    )
}

fn looks_truncated(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.contains("[truncated:") || trimmed.contains("[tool result replay truncated:")
}

fn path_from_arguments(arguments: &str) -> String {
    let trimmed = arguments.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return String::new();
    }
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) else {
        return String::new();
    };
    for key in ["path", "file_path"] {
        if let Some(Value::String(value)) = map.get(key)
            && !value.trim().is_empty()
        {
            return value.trim().to_owned();
        }
    }
    String::new()
}

#[derive(Default)]
struct Success {
    path: String,
    after: String,
    after_snake: String,
    diff: String,
    diff_snake: String,
}

/// A tool result read the way Go reads `replayEditSuccess`: names match
/// whatever their case, a wrong type anywhere discards the result, and a
/// repeated `success` object adds to the first.
fn read_success(content: &str) -> Option<Success> {
    if serde_json::from_str::<Value>(content).is_err() {
        return None;
    }
    if !matches!(
        serde_json::from_str::<Value>(content),
        Ok(Value::Object(_)) | Ok(Value::Null)
    ) {
        return None;
    }
    let mut success: Option<Success> = None;
    for (name, raw) in members(content) {
        if lower(&name) != "success" {
            continue;
        }
        match serde_json::from_str::<Value>(raw.get()).ok()? {
            Value::Null => success = None,
            Value::Object(_) => {
                let target = success.get_or_insert_with(Success::default);
                for (inner, value) in members(raw.get()) {
                    let slot = match lower(&inner).as_str() {
                        "path" => &mut target.path,
                        "afterfullfilecontent" => &mut target.after,
                        "after_full_file_content" => &mut target.after_snake,
                        "diffstring" => &mut target.diff,
                        "diff_string" => &mut target.diff_snake,
                        _ => continue,
                    };
                    match serde_json::from_str::<Value>(value.get()).ok()? {
                        Value::String(text) => *slot = text,
                        Value::Null => {}
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    success
}

fn first_non_empty<'a>(first: &'a str, second: &'a str) -> &'a str {
    if first.trim().is_empty() {
        second.trim()
    } else {
        first.trim()
    }
}

fn source_field(success: &Success) -> &'static str {
    let diff = first_non_empty(&success.diff_snake, &success.diff);
    if !diff.is_empty() && !looks_truncated(diff) {
        return "`success.diff_string`";
    }
    let after = first_non_empty(&success.after_snake, &success.after);
    if !after.is_empty() && !looks_truncated(after) {
        return "`success.after_full_file_content`";
    }
    ""
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditCandidate {
    pub tool_call_id: String,
    pub path: String,
    pub source_field: String,
}

/// The newest successful edit whose result still carries something to go
/// by.
pub fn extract_latest_successful_edit(messages: &[Message]) -> Option<EditCandidate> {
    let mut paths = std::collections::HashMap::new();
    for message in messages {
        if message.role.trim() != "assistant" {
            continue;
        }
        for call in &message.tool_calls {
            if !is_edit_tool(&call.function.name) {
                continue;
            }
            let id = call.id.trim();
            if id.is_empty() {
                continue;
            }
            let path = path_from_arguments(&call.function.arguments);
            if !path.is_empty() {
                paths.insert(id.to_owned(), path);
            }
        }
    }
    for message in messages.iter().rev() {
        if message.role.trim() != "tool" || !is_edit_tool(&message.name) {
            continue;
        }
        let id = message.tool_call_id.trim();
        if id.is_empty() {
            continue;
        }
        let Some(success) = read_success(&message.content) else {
            continue;
        };
        let mut path = success.path.trim().to_owned();
        if path.is_empty() {
            path = paths.get(id).cloned().unwrap_or_default();
        }
        if path.is_empty() {
            continue;
        }
        let field = source_field(&success);
        if field.is_empty() {
            continue;
        }
        return Some(EditCandidate {
            tool_call_id: id.to_owned(),
            path,
            source_field: field.to_owned(),
        });
    }
    None
}

/// The reminder about editing a file that was just edited.
pub fn latest_edit_reminder_text(candidate: &EditCandidate) -> String {
    format!(
        "<system_reminder>\nYou recently successfully edited {}.\n\nFor this file, the latest source of truth is the most recent successful {}, not earlier reads or memory.\n\nWhen modifying this file:\n- use PatchEdit with path, old_string, new_string, and optional replace_all\n- copy old_string exactly from the latest file content; line endings are not normalized or treated equivalently during matching\n- replace_all defaults to false, so old_string must match exactly one occurrence unless you intentionally set replace_all to true\n- new_string may be empty to delete old_string\n- preserve spaces, tabs, indentation, punctuation, and line endings exactly in old_string\n- only read the file again yourself if you need exact current content or extra context to choose a unique old_string\n</system_reminder>",
        quoted(&candidate.path),
        candidate.source_field
    )
}

/// One message of prompt context: where it comes from and its text (always
/// sent as a user message).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub source: &'static str,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reminders {
    pub system_parts: Vec<String>,
    pub contexts: Vec<Context>,
}

fn reminder(source: &'static str, content: &str) -> Context {
    Context {
        source,
        content: wrap_system_reminder(content),
    }
}

fn with_attention(mut result: Reminders, latest_user_text: &str) -> Reminders {
    let intent = latest_user_intent_text(latest_user_text);
    if !intent.is_empty() {
        result.contexts.push(reminder("latest_user_intent", intent));
    }
    if !latest_user_text.trim().is_empty() {
        result.contexts.push(Context {
            source: "current_user_request",
            content: current_user_request_text(latest_user_text),
        });
    }
    result
}

/// What a turn is given (Go `DefaultReminderInjector.Inject`): the mode's
/// standing reminders, the contracts as prompt context, the latest
/// successful edit in agent mode, and the attention to the user's request
/// — everything but the debug mode, which is its asset alone. The
/// conversation supplies what Go reads off it: the subagent type name, the
/// current plan projection, the debug session ids.
pub fn inject(
    mode: AgentMode,
    conversation: Option<&crate::history::ConversationFile>,
    replay: &[Message],
    latest_user_text: &str,
) -> Reminders {
    let mode = match mode {
        AgentMode::Agent
        | AgentMode::Ask
        | AgentMode::Plan
        | AgentMode::Debug
        | AgentMode::Multitask => mode,
        _ => AgentMode::Agent,
    };
    let child_subagent = conversation
        .map(|conversation| !conversation.subagent_type_name.trim().is_empty())
        .unwrap_or(false);
    if child_subagent {
        return with_attention(
            Reminders {
                system_parts: Vec::new(),
                contexts: vec![
                    reminder("subagent_contract", &subagent_contract_text()),
                    reminder(
                        "active_mode_contract",
                        current_mode_contract_text(mode, true),
                    ),
                ],
            },
            latest_user_text,
        );
    }
    if mode == AgentMode::Debug {
        return match conversation {
            Some(conversation) => debug_mode_reminders(conversation),
            None => debug_mode_reminders(&crate::history::ConversationFile::default()),
        };
    }
    let has_current_plan = crate::checkpoint_projection::project_has_plan(conversation);
    let mut result = Reminders {
        system_parts: system_parts(mode, has_current_plan)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        contexts: vec![reminder(
            "active_mode_contract",
            current_mode_contract_text(mode, false),
        )],
    };
    if mode == AgentMode::Plan {
        let plan = cursor_core::prompt::must_read_plan_system_reminder()
            .expect("the embedded plan reminder asset");
        let plan = plan.trim();
        if !plan.is_empty() {
            result
                .contexts
                .insert(0, reminder("plan_turn_contract", plan));
        }
        return with_attention(result, latest_user_text);
    }
    if mode != AgentMode::Agent {
        return with_attention(result, latest_user_text);
    }
    if let Some(candidate) = extract_latest_successful_edit(replay) {
        result.contexts.push(Context {
            source: "latest_edit_reminder",
            content: latest_edit_reminder_text(&candidate).trim().to_owned(),
        });
    }
    with_attention(result, latest_user_text)
}
