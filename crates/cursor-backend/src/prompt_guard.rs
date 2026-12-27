//! Size limits on text that goes into a prompt (Go
//! `backend/forwarder/prompt_guard.go`).

/// Characters allowed for a request's own system prompt.
pub(crate) const CUSTOM_SYSTEM_PROMPT_CHARS: usize = 32_000;

/// Keeps the head and tail of a text longer than `limit` characters, saying in
/// between what was cut.
pub(crate) fn truncate(label: &str, text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let notice = format!(
        "\n\n[truncated: {} exceeded {limit} chars; kept head and tail from {total} chars]\n\n",
        label.trim()
    );
    let keep = limit.saturating_sub(notice.chars().count());
    if keep == 0 {
        return text.chars().take(limit).collect();
    }
    let head = keep * 2 / 3;
    let mut out: String = text.chars().take(head).collect();
    out.push_str(&notice);
    out.extend(text.chars().skip(total - (keep - head)));
    out
}

/// Characters kept of one rule.
pub const RULE_CHARS: usize = 6000;
/// Characters kept of all rules together.
pub const RULES_TOTAL_CHARS: usize = 24_000;
/// How many rules are kept.
pub const RULES_MAX_COUNT: usize = 40;

/// The rules that fit: those with text, each cut to size, within the count
/// and total limits (Go `guardCursorRules`).
pub fn guard_cursor_rules(
    rules: &[cursor_proto::agent::v1::CursorRule],
) -> Vec<cursor_proto::agent::v1::CursorRule> {
    let mut result = Vec::new();
    let mut remaining = RULES_TOTAL_CHARS;
    for rule in rules {
        if result.len() >= RULES_MAX_COUNT {
            continue;
        }
        let content = rule.content.trim();
        if content.is_empty() {
            continue;
        }
        let limit = RULE_CHARS.min(remaining);
        if limit == 0 {
            break;
        }
        let mut kept = rule.clone();
        kept.content = truncate("request_context.rules.content", content, limit);
        remaining = remaining.saturating_sub(kept.content.chars().count());
        result.push(kept);
    }
    result
}

/// Characters allowed for the user's text.
pub(crate) const USER_TEXT_CHARS: usize = 32_000;
/// Characters allowed for the rich text.
pub(crate) const USER_RICH_TEXT_CHARS: usize = 32_000;
/// Characters allowed for a subagent's reminder.
pub(crate) const SUBAGENT_REMINDER_CHARS: usize = 12_000;
/// Characters kept of one selected file.
pub(crate) const SELECTED_FILE_CHARS: usize = 16_000;
/// Characters kept of all selected files together.
pub(crate) const SELECTED_FILES_TOTAL_CHARS: usize = 64_000;
/// How many selected files are kept.
pub(crate) const SELECTED_FILES_MAX_COUNT: usize = 12;
/// Characters kept of a cursor command's name.
pub(crate) const CURSOR_COMMAND_NAME_CHARS: usize = 256;
/// Characters kept of one cursor command.
pub(crate) const CURSOR_COMMAND_CHARS: usize = 12_000;
/// Characters kept of all cursor commands together.
pub(crate) const CURSOR_COMMANDS_TOTAL_CHARS: usize = 32_000;
/// How many cursor commands are kept.
pub(crate) const CURSOR_COMMANDS_MAX_COUNT: usize = 8;
/// Characters kept of one request file.
pub(crate) const REQUEST_FILE_CHARS: usize = 16_000;
/// Characters kept of all request files together.
pub(crate) const REQUEST_FILES_TOTAL_CHARS: usize = 64_000;
/// How many request files are kept.
pub(crate) const REQUEST_FILES_MAX_COUNT: usize = 12;
/// Characters kept of a skill's description.
pub(crate) const SKILL_DESCRIPTION_CHARS: usize = 800;
/// Characters kept of all skill descriptions together.
pub(crate) const SKILL_DESCRIPTIONS_TOTAL: usize = 16_000;
/// How many skill descriptors are kept.
pub(crate) const SKILL_DESCRIPTORS_MAX_COUNT: usize = 32;
/// Characters kept of an agent skill's content.
pub(crate) const AGENT_SKILL_CONTENT_CHARS: usize = 6_000;
/// How many agent skills are kept (also the extra-context cap).
pub(crate) const AGENT_SKILLS_MAX_COUNT: usize = 16;
/// Characters kept of a realtime text.
pub(crate) const REALTIME_TEXT_CHARS: usize = 12_000;

use cursor_proto::agent::v1::{
    AgentSkill, SelectedContext, SelectedCursorCommand, SelectedFile, SkillDescriptor, UserMessage,
};

/// The user message that goes into history: oversized text cut to size
/// (Go `normalizeUserMessageForStorage`). The input is not mutated.
pub fn normalize_user_message_for_storage(user_message: &UserMessage) -> UserMessage {
    let mut cloned = user_message.clone();
    cloned.text = truncate("user_message.text", &cloned.text, USER_TEXT_CHARS);
    if let Some(rich_text) = cloned.rich_text.as_deref() {
        let rich_text = rich_text.trim();
        if !rich_text.is_empty() {
            cloned.rich_text = Some(truncate(
                "user_message.rich_text",
                rich_text,
                USER_RICH_TEXT_CHARS,
            ));
        }
    }
    if let Some(reminder) = cloned.subagent_system_reminder.as_deref() {
        let reminder = reminder.trim();
        if !reminder.is_empty() {
            cloned.subagent_system_reminder = Some(truncate(
                "user_message.subagent_system_reminder",
                reminder,
                SUBAGENT_REMINDER_CHARS,
            ));
        }
    }
    if let Some(selected) = cloned.selected_context.take() {
        cloned.selected_context = Some(guard_selected_context(&selected));
    }
    cloned
}

/// Go `guardSelectedContext`.
pub fn guard_selected_context(selected_context: &SelectedContext) -> SelectedContext {
    let mut cloned = selected_context.clone();
    cloned.files = guard_selected_files(&cloned.files);
    cloned.cursor_commands = guard_selected_cursor_commands(&cloned.cursor_commands);
    cloned.selected_skills = guard_agent_skills(&cloned.selected_skills);
    cloned.extra_context = guard_string_slice(
        &cloned.extra_context,
        "selected_context.extra_context",
        REALTIME_TEXT_CHARS,
        REALTIME_TEXT_CHARS,
        AGENT_SKILLS_MAX_COUNT,
    );
    cloned
}

/// Go `guardSelectedCursorCommands`.
pub fn guard_selected_cursor_commands(
    commands: &[SelectedCursorCommand],
) -> Vec<SelectedCursorCommand> {
    let mut result = Vec::new();
    let mut remaining = CURSOR_COMMANDS_TOTAL_CHARS;
    for command in commands {
        if result.len() >= CURSOR_COMMANDS_MAX_COUNT {
            continue;
        }
        let content = command.content.trim();
        if content.is_empty() {
            continue;
        }
        let limit = CURSOR_COMMAND_CHARS.min(remaining);
        if limit == 0 {
            break;
        }
        let mut cloned = command.clone();
        cloned.name = truncate(
            "selected_context.cursor_commands.name",
            cloned.name.trim(),
            CURSOR_COMMAND_NAME_CHARS,
        );
        cloned.content = truncate("selected_context.cursor_commands.content", content, limit);
        remaining = remaining.saturating_sub(cloned.content.chars().count());
        result.push(cloned);
    }
    result
}

/// Go `guardSelectedFiles`.
pub fn guard_selected_files(files: &[SelectedFile]) -> Vec<SelectedFile> {
    let mut result = Vec::new();
    let mut remaining = SELECTED_FILES_TOTAL_CHARS;
    for file in files {
        if result.len() >= SELECTED_FILES_MAX_COUNT {
            continue;
        }
        let content = file.content.trim();
        if content.is_empty() {
            continue;
        }
        let limit = SELECTED_FILE_CHARS.min(remaining);
        if limit == 0 {
            break;
        }
        let mut cloned = file.clone();
        cloned.content = truncate("selected_context.files.content", content, limit);
        remaining = remaining.saturating_sub(cloned.content.chars().count());
        result.push(cloned);
    }
    result
}

/// Go `guardSkillDescriptors`.
pub fn guard_skill_descriptors(descriptors: &[SkillDescriptor]) -> Vec<SkillDescriptor> {
    let mut result = Vec::new();
    let mut remaining = SKILL_DESCRIPTIONS_TOTAL;
    for descriptor in descriptors {
        if result.len() >= SKILL_DESCRIPTORS_MAX_COUNT {
            continue;
        }
        let description = descriptor.description.trim();
        if description.is_empty() {
            continue;
        }
        let limit = SKILL_DESCRIPTION_CHARS.min(remaining);
        if limit == 0 {
            break;
        }
        let mut cloned = descriptor.clone();
        cloned.description = truncate("skill.description", description, limit);
        remaining = remaining.saturating_sub(cloned.description.chars().count());
        result.push(cloned);
    }
    result
}

/// Go `guardAgentSkills`.
pub fn guard_agent_skills(skills: &[AgentSkill]) -> Vec<AgentSkill> {
    let mut result = Vec::new();
    for skill in skills {
        if result.len() >= AGENT_SKILLS_MAX_COUNT {
            continue;
        }
        let mut cloned = skill.clone();
        let content = cloned.content.trim().to_owned();
        if !content.is_empty() {
            cloned.content = truncate("agent_skill.content", &content, AGENT_SKILL_CONTENT_CHARS);
        }
        let description = cloned.description.trim().to_owned();
        if !description.is_empty() {
            cloned.description = truncate(
                "agent_skill.description",
                &description,
                SKILL_DESCRIPTION_CHARS,
            );
        }
        result.push(cloned);
    }
    result
}

/// The entries of a string map that fit: blank keys and values dropped, the
/// first trimmed key wins, keys sorted, values cut inside the count and total
/// limits (Go `guardStringMap`). An empty answer is no answer at all.
pub fn guard_string_map(
    input: &std::collections::BTreeMap<String, String>,
    label: &str,
    item_limit: usize,
    total_limit: usize,
    max_items: usize,
) -> std::collections::BTreeMap<String, String> {
    use std::collections::BTreeMap;
    let mut keys: Vec<String> = Vec::new();
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in input {
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || value.is_empty() {
            continue;
        }
        if values.contains_key(key) {
            continue;
        }
        keys.push(key.to_owned());
        values.insert(key.to_owned(), value.to_owned());
    }
    keys.sort();
    let mut result = BTreeMap::new();
    let mut remaining = total_limit;
    for key in keys {
        if result.len() >= max_items {
            break;
        }
        let content = &values[&key];
        if content.is_empty() {
            continue;
        }
        let limit = item_limit.min(remaining);
        if limit == 0 {
            break;
        }
        let truncated = truncate(label, content, limit);
        remaining = remaining.saturating_sub(truncated.chars().count());
        result.insert(key, truncated);
    }
    result
}

/// The items of a string list that fit (Go `guardStringSlice`).
pub fn guard_string_slice(
    input: &[String],
    label: &str,
    item_limit: usize,
    total_limit: usize,
    max_items: usize,
) -> Vec<String> {
    let mut result = Vec::new();
    let mut remaining = total_limit;
    for item in input {
        if result.len() >= max_items {
            break;
        }
        let content = item.trim();
        if content.is_empty() {
            continue;
        }
        let limit = item_limit.min(remaining);
        if limit == 0 {
            break;
        }
        let truncated = truncate(label, content, limit);
        remaining = remaining.saturating_sub(truncated.chars().count());
        result.push(truncated);
    }
    result
}

/// The custom system prompt of a run request, truncated the way Go
/// guards `run_request.custom_system_prompt`.
pub fn truncate_custom_system_prompt(text: &str) -> String {
    truncate(
        "run_request.custom_system_prompt",
        text,
        CUSTOM_SYSTEM_PROMPT_CHARS,
    )
}
