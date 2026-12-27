//! How a request's context is normalized for storage and what can be
//! collected from it (Go `backend/forwarder/request_context.go` plus the
//! storage guard in `prompt_guard.go`).
//!
//! Turn one persists the static half of the context — rules, skills, file
//! contents — so later turns only carry what changes in real time. Skills
//! arrive through three doors (skill options, agent skills, rules pointing
//! at SKILL.md files) and are merged into one descriptor list keyed by
//! their readme path.

use std::collections::BTreeMap;

use cursor_proto::agent::v1::cursor_rule_type::Type as CursorRuleTypeKind;
use cursor_proto::agent::v1::{
    AgentSkill, CursorRule, McpFileSystemOptions, McpToolDefinition, McpTools, PackageType,
    RequestContext, SkillDescriptor, SkillOptions,
};

use crate::go_path;
use crate::prompt_guard::{
    REALTIME_TEXT_CHARS, REQUEST_FILE_CHARS, REQUEST_FILES_MAX_COUNT, REQUEST_FILES_TOTAL_CHARS,
    guard_cursor_rules, guard_skill_descriptors, guard_string_map, truncate,
};

fn first_non_empty(a: String, b: String) -> String {
    if a.is_empty() { b } else { a }
}

/// The context of a run request with the assets that arrived beside it
/// merged in (Go `mergeRequestContextAssets`). An empty merged answer is
/// no context at all.
pub fn merge_request_context_assets(
    base: Option<&RequestContext>,
    skills: Option<&SkillOptions>,
    mcp_tools: Option<&McpTools>,
    mcp_file_system: Option<&McpFileSystemOptions>,
) -> Option<RequestContext> {
    let mut merged = base.cloned().unwrap_or_default();
    if let Some(options) = skills {
        merged.skill_options = Some(options.clone());
    }
    if let Some(tools) = mcp_tools {
        merged.tools = clone_mcp_tool_definitions(&tools.mcp_tools);
    }
    if let Some(options) = mcp_file_system {
        merged.mcp_file_system_options = Some(options.clone());
    }
    // Go checks proto.Size(merged) == 0: nothing set at all.
    use prost::Message;
    if merged.encoded_len() == 0 {
        return None;
    }
    Some(merged)
}

fn clone_mcp_tool_definitions(definitions: &[McpToolDefinition]) -> Vec<McpToolDefinition> {
    definitions.to_vec()
}

/// The context as it is written into history. Turn one keeps the static
/// half; later turns only keep what changes in real time (Go
/// `normalizeRequestContextForStorageMode`).
pub fn normalize_request_context_for_storage_mode(
    request_context: &RequestContext,
    include_static: bool,
) -> Option<RequestContext> {
    if !include_static {
        return normalize_realtime_request_context_for_storage(request_context);
    }
    let mut cloned = request_context.clone();
    let descriptors = collect_skill_descriptors(&cloned);
    cloned.rules = filter_non_skill_rules(&cloned.rules);
    cloned.agent_skills = Vec::new();
    let descriptors = guard_skill_descriptors(&descriptors);
    cloned.skill_options = if descriptors.is_empty() {
        None
    } else {
        Some(SkillOptions {
            skill_descriptors: descriptors,
        })
    };
    guard_request_context_for_storage(&mut cloned);
    Some(cloned)
}

/// Go `guardRequestContextForStorage`: the storage-size guards applied in
/// place on the static context.
pub fn guard_request_context_for_storage(request_context: &mut RequestContext) {
    request_context.rules = guard_cursor_rules(&request_context.rules);
    request_context.non_file_rules = guard_cursor_rules(&request_context.non_file_rules);
    let file_contents: BTreeMap<String, String> = request_context
        .file_contents
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    request_context.file_contents = guard_string_map(
        &file_contents,
        "request_context.file_contents",
        REQUEST_FILE_CHARS,
        REQUEST_FILES_TOTAL_CHARS,
        REQUEST_FILES_MAX_COUNT,
    )
    .into_iter()
    .collect();
    for (field, label) in [
        (
            &mut request_context.user_intent_summary,
            "request_context.user_intent_summary",
        ),
        (
            &mut request_context.hooks_additional_context,
            "request_context.hooks_additional_context",
        ),
        (
            &mut request_context.commit_attribution_message,
            "request_context.commit_attribution_message",
        ),
        (
            &mut request_context.pr_attribution_message,
            "request_context.pr_attribution_message",
        ),
    ] {
        if let Some(text) = field.as_deref() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                *field = Some(truncate(label, trimmed, REALTIME_TEXT_CHARS));
            }
        }
    }
}

/// The realtime half: workspace marker, non-skill rules, file contents and
/// the realtime strings — nothing else (Go
/// `normalizeRealtimeRequestContextForStorage`). Nothing real means no
/// entry at all.
pub fn normalize_realtime_request_context_for_storage(
    request_context: &RequestContext,
) -> Option<RequestContext> {
    let mut normalized = RequestContext::default();
    if let Some(options) = request_context.mcp_file_system_options.as_ref() {
        let workspace_root = options.workspace_project_dir.trim();
        if !workspace_root.is_empty() {
            // Only the workspace scope marker survives. Enabled=false and no
            // descriptors mean the prompt projection emits no MCP section.
            normalized.mcp_file_system_options = Some(McpFileSystemOptions {
                workspace_project_dir: workspace_root.to_owned(),
                ..Default::default()
            });
        }
    }
    normalized.rules = guard_cursor_rules(&filter_non_skill_rules(&request_context.rules));
    normalized.non_file_rules = guard_cursor_rules(&request_context.non_file_rules);
    let file_contents = normalize_realtime_file_contents(&request_context.file_contents);
    if !file_contents.is_empty() {
        normalized.file_contents = file_contents.into_iter().collect();
    }
    for (source, target, label) in [
        (
            &request_context.user_intent_summary,
            &mut normalized.user_intent_summary,
            "request_context.user_intent_summary",
        ),
        (
            &request_context.hooks_additional_context,
            &mut normalized.hooks_additional_context,
            "request_context.hooks_additional_context",
        ),
        (
            &request_context.commit_attribution_message,
            &mut normalized.commit_attribution_message,
            "request_context.commit_attribution_message",
        ),
        (
            &request_context.pr_attribution_message,
            &mut normalized.pr_attribution_message,
            "request_context.pr_attribution_message",
        ),
    ] {
        if let Some(text) = source.as_deref() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                *target = Some(truncate(label, trimmed, REALTIME_TEXT_CHARS));
            }
        }
    }
    if !has_realtime_request_context_content(&normalized) {
        return None;
    }
    Some(normalized)
}

fn normalize_realtime_file_contents(
    file_contents: &std::collections::HashMap<String, String>,
) -> BTreeMap<String, String> {
    let mut normalized = BTreeMap::new();
    for (path, content) in file_contents {
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() || content.trim().is_empty() {
            continue;
        }
        normalized.insert(trimmed_path.to_owned(), content.clone());
    }
    if normalized.is_empty() {
        return normalized;
    }
    guard_string_map(
        &normalized,
        "request_context.file_contents",
        REQUEST_FILE_CHARS,
        REQUEST_FILES_TOTAL_CHARS,
        REQUEST_FILES_MAX_COUNT,
    )
}

fn has_realtime_request_context_content(request_context: &RequestContext) -> bool {
    !request_context.rules.is_empty()
        || !request_context.non_file_rules.is_empty()
        || !request_context.file_contents.is_empty()
        || request_context
            .mcp_file_system_options
            .as_ref()
            .is_some_and(|options| !options.workspace_project_dir.trim().is_empty())
        || request_context
            .user_intent_summary
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
        || request_context
            .hooks_additional_context
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
        || request_context
            .commit_attribution_message
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
        || request_context
            .pr_attribution_message
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
}

/// The skill descriptors a context carries, merged by readme path in
/// arrival order: the skill options first, then agent skills, then rules
/// pointing at SKILL.md files (Go `collectSkillDescriptors`).
pub fn collect_skill_descriptors(request_context: &RequestContext) -> Vec<SkillDescriptor> {
    let mut ordered_keys: Vec<String> = Vec::new();
    let mut by_key: BTreeMap<String, SkillDescriptor> = BTreeMap::new();
    let mut add_descriptor = |descriptor: Option<SkillDescriptor>| {
        let Some(normalized) = descriptor.and_then(|d| normalize_skill_descriptor(&d)) else {
            return;
        };
        let key = skill_descriptor_key(&normalized);
        if key.is_empty() {
            return;
        }
        if let Some(existing) = by_key.get_mut(&key) {
            merge_skill_descriptor(existing, &normalized);
            return;
        }
        ordered_keys.push(key.clone());
        by_key.insert(key, normalized);
    };
    if let Some(options) = request_context.skill_options.as_ref() {
        for descriptor in &options.skill_descriptors {
            add_descriptor(Some(descriptor.clone()));
        }
    }
    for skill in &request_context.agent_skills {
        add_descriptor(skill_descriptor_from_agent_skill(skill));
    }
    for rule in &request_context.rules {
        if is_skill_file_path(&rule.full_path) {
            add_descriptor(skill_descriptor_from_cursor_rule(rule));
        }
    }
    ordered_keys
        .iter()
        .filter_map(|key| by_key.get(key).cloned())
        .collect()
}

/// The rules that are not skill files (Go `filterNonSkillRules`).
pub fn filter_non_skill_rules(rules: &[CursorRule]) -> Vec<CursorRule> {
    rules
        .iter()
        .filter(|rule| !is_skill_file_path(&rule.full_path))
        .cloned()
        .collect()
}

fn skill_descriptor_from_agent_skill(skill: &AgentSkill) -> Option<SkillDescriptor> {
    let full_path = skill.full_path.trim();
    if full_path.is_empty() {
        return None;
    }
    let parse_error = skill.parse_error.as_deref().unwrap_or("").trim();
    let mut descriptor = SkillDescriptor {
        name: infer_skill_name(full_path),
        description: skill.description.trim().to_owned(),
        folder_path: go_path::dir(full_path),
        enabled: parse_error.is_empty(),
        readme_file_path: full_path.to_owned(),
        package_type: infer_skill_package_type(full_path) as i32,
        ..Default::default()
    };
    if !parse_error.is_empty() {
        descriptor.parse_error = Some(parse_error.to_owned());
    }
    Some(descriptor)
}

fn skill_descriptor_from_cursor_rule(rule: &CursorRule) -> Option<SkillDescriptor> {
    let full_path = rule.full_path.trim();
    if full_path.is_empty() || !is_skill_file_path(full_path) {
        return None;
    }
    let mut description = "";
    if let Some(rule_type) = rule.r#type.as_ref()
        && let Some(CursorRuleTypeKind::AgentFetched(fetched)) = rule_type.r#type.as_ref()
    {
        description = fetched.description.trim();
    }
    let parse_error = rule.parse_error.as_deref().unwrap_or("").trim();
    let mut descriptor = SkillDescriptor {
        name: infer_skill_name(full_path),
        description: description.to_owned(),
        folder_path: go_path::dir(full_path),
        enabled: parse_error.is_empty(),
        readme_file_path: full_path.to_owned(),
        package_type: infer_skill_package_type(full_path) as i32,
        ..Default::default()
    };
    if !parse_error.is_empty() {
        descriptor.parse_error = Some(parse_error.to_owned());
    }
    Some(descriptor)
}

fn normalize_skill_descriptor(descriptor: &SkillDescriptor) -> Option<SkillDescriptor> {
    let mut cloned = descriptor.clone();
    cloned.name = cloned.name.trim().to_owned();
    cloned.description = cloned.description.trim().to_owned();
    cloned.folder_path = cloned.folder_path.trim().to_owned();
    cloned.readme_file_path = cloned.readme_file_path.trim().to_owned();
    if cloned.readme_file_path.is_empty() && !cloned.folder_path.is_empty() {
        cloned.readme_file_path = go_path::join(&[&cloned.folder_path, "SKILL.md"]);
    }
    if cloned.folder_path.is_empty() && !cloned.readme_file_path.is_empty() {
        cloned.folder_path = go_path::dir(&cloned.readme_file_path);
    }
    if cloned.name.is_empty() {
        cloned.name = infer_skill_name(&cloned.readme_file_path);
    }
    if cloned.package_type == PackageType::Unspecified as i32 {
        cloned.package_type = infer_skill_package_type(&first_non_empty(
            cloned.readme_file_path.clone(),
            cloned.folder_path.clone(),
        )) as i32;
    }
    if cloned.readme_file_path.is_empty() || cloned.description.is_empty() {
        return None;
    }
    Some(cloned)
}

fn merge_skill_descriptor(target: &mut SkillDescriptor, candidate: &SkillDescriptor) {
    if target.description.trim().is_empty() && !candidate.description.trim().is_empty() {
        target.description = candidate.description.trim().to_owned();
    }
    if target.readme_file_path.trim().is_empty() && !candidate.readme_file_path.trim().is_empty() {
        target.readme_file_path = candidate.readme_file_path.trim().to_owned();
    }
    if target.folder_path.trim().is_empty() && !candidate.folder_path.trim().is_empty() {
        target.folder_path = candidate.folder_path.trim().to_owned();
    }
    if !target.enabled && candidate.enabled {
        target.enabled = true;
    }
    if target.package_type == PackageType::Unspecified as i32
        && candidate.package_type != PackageType::Unspecified as i32
    {
        target.package_type = candidate.package_type;
    }
    if target
        .parse_error
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
        && let Some(parse_error) = candidate.parse_error.as_deref()
    {
        let parse_error = parse_error.trim();
        if !parse_error.is_empty() {
            target.parse_error = Some(parse_error.to_owned());
        }
    }
}

fn skill_descriptor_key(descriptor: &SkillDescriptor) -> String {
    let readme = descriptor.readme_file_path.trim();
    if !readme.is_empty() {
        return readme.to_owned();
    }
    let folder = descriptor.folder_path.trim();
    if !folder.is_empty() {
        return folder.to_owned();
    }
    descriptor.name.trim().to_owned()
}

/// The skill's display name from its path: the folder of a SKILL.md, the
/// stem of any other file (Go `inferSkillName`).
pub fn infer_skill_name(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if go_path::base(trimmed).eq_ignore_ascii_case("SKILL.md") {
        return go_path::base(&go_path::dir(trimmed)).trim().to_owned();
    }
    let base = go_path::base(trimmed);
    let extension = go_path::ext(&base);
    base[..base.len() - extension.len()].trim().to_owned()
}

/// Where a skill path says the skill came from (Go `inferSkillPackageType`).
pub fn infer_skill_package_type(path: &str) -> PackageType {
    let normalized = path.trim().to_lowercase();
    if normalized.contains("/.agents/skills/") {
        return PackageType::CursorProject;
    }
    if normalized.contains("/.cursor/skills/")
        || normalized.contains("/.cursor/skills-cursor/")
        || normalized.contains("/.codex/skills/")
    {
        return PackageType::CursorPersonal;
    }
    PackageType::Unspecified
}

/// A path naming a SKILL.md file, case aside (Go `isSkillFilePath`).
pub fn is_skill_file_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    go_path::base(trimmed).eq_ignore_ascii_case("SKILL.md")
}
