//! Skills kept as `<root>/<name>/SKILL.md`: reading the manifest, the legacy
//! folder scan and the `<agent_skills>` prompt section (Go `skill_store.go`;
//! the multi-source scan and the activation scoring live elsewhere).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::prompt::SKILL_USAGE_INSTRUCTIONS;
use crate::user_rules::escape_prompt_text;

pub const MAX_METADATA_BYTES: usize = 16 * 1024;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_DESCRIPTION_BYTES: usize = 8 * 1024;
pub const MAX_VERSION_BYTES: usize = 256;

/// One reason a manifest is not valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: String,
    pub message: String,
}

impl Diagnostic {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Diagnostic {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// A skill found on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlobalSkill {
    pub name: String,
    pub description: String,
    pub version: String,
    pub content_hash: String,
    pub diagnostics: Vec<Diagnostic>,
    /// Absolute path of the SKILL.md.
    pub full_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Metadata {
    pub name: String,
    pub description: String,
    pub version: String,
}

/// The header of a manifest and whether it was fenced by `---` lines (YAML)
/// or the older form that starts with `key: value` lines.
pub fn extract_frontmatter(content: &str) -> (String, bool) {
    let content = content.replace("\r\n", "\n");
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let lines: Vec<&str> = content.split('\n').collect();
    let mut start = 0;
    while start < lines.len() && lines[start].trim().is_empty() {
        start += 1;
    }
    let standard = start < lines.len() && lines[start].trim() == "---";
    if standard {
        start += 1;
    }
    let mut end = lines.len();
    for (i, line) in lines.iter().enumerate().skip(start) {
        if line.trim() == "---" {
            end = i;
            break;
        }
    }
    let start = start.min(end);
    (lines[start..end].join("\n"), standard)
}

/// Takes off one pair of matching quotes.
pub fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &value[1..value.len() - 1];
        }
    }
    value
}

fn parse_legacy(content: &str) -> Metadata {
    let mut metadata = Metadata::default();
    for line in content.split('\n') {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("name:") {
            metadata.name = unquote(rest.trim()).to_owned();
        } else if let Some(rest) = line.strip_prefix("description:") {
            metadata.description = unquote(rest.trim()).to_owned();
        } else if let Some(rest) = line.strip_prefix("version:") {
            metadata.version = unquote(rest.trim()).to_owned();
        }
    }
    metadata
}

fn validate(metadata: &Metadata) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut check = |field: &str, value: &str, max: usize, required: bool| {
        if required && value.is_empty() {
            diagnostics.push(Diagnostic::new(
                format!("{field}_required"),
                format!("skill manifest {field} is required"),
            ));
            return;
        }
        if value.len() > max {
            diagnostics.push(Diagnostic::new(
                format!("{field}_too_large"),
                format!("skill manifest {field} exceeds {max} bytes"),
            ));
        }
        if value.chars().any(char::is_control) {
            diagnostics.push(Diagnostic::new(
                format!("{field}_control_character"),
                format!("skill manifest {field} contains a control character"),
            ));
        }
    };
    check("name", &metadata.name, MAX_NAME_BYTES, true);
    check(
        "description",
        &metadata.description,
        MAX_DESCRIPTION_BYTES,
        true,
    );
    check("version", &metadata.version, MAX_VERSION_BYTES, false);
    diagnostics
}

/// Reads the name, description and version of a manifest, with what is wrong
/// with it.
pub fn parse_manifest(data: &[u8]) -> (Metadata, Vec<Diagnostic>) {
    let (frontmatter, standard) = extract_frontmatter(&String::from_utf8_lossy(data));
    if frontmatter.len() > MAX_METADATA_BYTES {
        return (
            Metadata::default(),
            vec![Diagnostic::new(
                "metadata_too_large",
                format!("skill manifest metadata exceeds {MAX_METADATA_BYTES} bytes"),
            )],
        );
    }
    let mut metadata = if standard {
        match parse_yaml(&frontmatter) {
            Some(metadata) => metadata,
            None => {
                return (
                    Metadata::default(),
                    vec![Diagnostic::new(
                        "invalid_yaml",
                        "skill manifest metadata is not valid YAML",
                    )],
                );
            }
        }
    } else {
        parse_legacy(&frontmatter)
    };
    metadata.name = metadata.name.trim().to_owned();
    metadata.description = metadata.description.trim().to_owned();
    metadata.version = metadata.version.trim().to_owned();
    let diagnostics = validate(&metadata);
    (metadata, diagnostics)
}

fn parse_yaml(text: &str) -> Option<Metadata> {
    if text.trim().is_empty() {
        return Some(Metadata::default());
    }
    let mut metadata = serde_yaml_ng::from_str::<Option<Metadata>>(text)
        .ok()?
        .unwrap_or_default();
    // A null value reads as the text `null` above but means "not set".
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Raw {
        name: serde_yaml_ng::Value,
        description: serde_yaml_ng::Value,
        version: serde_yaml_ng::Value,
    }
    if let Ok(Some(raw)) = serde_yaml_ng::from_str::<Option<Raw>>(text) {
        if raw.name.is_null() {
            metadata.name.clear();
        }
        if raw.description.is_null() {
            metadata.description.clear();
        }
        if raw.version.is_null() {
            metadata.version.clear();
        }
    }
    Some(metadata)
}

/// Makes a path absolute and lexically clean, as Go's `filepath.Abs` does.
pub fn absolute_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean.pop() {
                    clean.push("..");
                }
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean
}

/// Reads a SKILL.md; the flag says whether it is valid.
pub fn read_skill_file(path: &Path) -> (GlobalSkill, bool) {
    let abs = absolute_path(path).to_string_lossy().into_owned();
    let Ok(data) = std::fs::read(path) else {
        return (
            GlobalSkill {
                full_path: abs,
                diagnostics: vec![Diagnostic::new(
                    "read_error",
                    "skill manifest could not be read",
                )],
                ..GlobalSkill::default()
            },
            false,
        );
    };
    let (metadata, diagnostics) = parse_manifest(&data);
    let valid = diagnostics.is_empty();
    (
        GlobalSkill {
            name: metadata.name,
            description: metadata.description,
            version: metadata.version,
            content_hash: hex::encode(Sha256::digest(&data)),
            diagnostics,
            full_path: abs,
        },
        valid,
    )
}

/// Scans `<root>/<name>/SKILL.md`; invalid manifests are left out.
pub fn scan_legacy_root(root: &Path) -> Result<Vec<GlobalSkill>, String> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("scan skills dir: {e}")),
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut skills = Vec::new();
    for entry in paths {
        // `metadata` follows links, as a folder behind a link should count.
        if !std::fs::metadata(&entry)
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let (skill, valid) = read_skill_file(&entry.join("SKILL.md"));
        if valid {
            skills.push(skill);
        }
    }
    Ok(skills)
}

/// Lower-cases as Go's `strings.ToLower` does: letter by letter, so `İ`
/// becomes `i` and a final sigma stays `σ`.
pub fn go_lower(text: &str) -> String {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// Whether a kind of source is switched on; no settings means all are.
pub fn source_enabled(sources: Option<&HashMap<String, bool>>, source: &str) -> bool {
    let Some(sources) = sources else {
        return true;
    };
    sources
        .get(&go_lower(source.trim()))
        .copied()
        .unwrap_or(true)
}

pub fn has_enabled_setting(settings: Option<&HashMap<String, bool>>) -> bool {
    settings.is_some_and(|s| s.values().any(|enabled| *enabled))
}

/// The settings with trimmed, lower-case keys; none when empty.
pub fn clone_setting_map(source: &HashMap<String, bool>) -> Option<HashMap<String, bool>> {
    if source.is_empty() {
        return None;
    }
    let mut cloned = HashMap::new();
    for (key, value) in source {
        let key = go_lower(key.trim());
        if !key.is_empty() {
            cloned.insert(key, *value);
        }
    }
    Some(cloned)
}

/// The key a path is compared by: cleaned, and lower-case on Windows.
pub fn path_key(path: &str) -> String {
    let path = path.trim();
    if path.is_empty() {
        return String::new();
    }
    let mut clean = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean.pop() {
                    clean.push("..");
                }
            }
            other => clean.push(other.as_os_str()),
        }
    }
    let key = if clean.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        clean.to_string_lossy().into_owned()
    };
    if cfg!(windows) { go_lower(&key) } else { key }
}

pub fn filter_excluding_paths(
    skills: Vec<GlobalSkill>,
    excluded: &HashSet<String>,
) -> Vec<GlobalSkill> {
    if skills.is_empty() || excluded.is_empty() {
        return skills;
    }
    skills
        .into_iter()
        .filter(|skill| !excluded.contains(&path_key(&skill.full_path)))
        .collect()
}

/// The `<agent_skills>` section for the skills, with how many it lists.
pub fn agent_skills_section(skills: &[GlobalSkill]) -> (String, usize) {
    if skills.is_empty() {
        return (String::new(), 0);
    }
    let mut lines = vec![
        "<agent_skills>".to_owned(),
        SKILL_USAGE_INSTRUCTIONS.to_owned(),
        "<available_skills description=\"Additional enabled skills discovered in configured skill directories.\">".to_owned(),
    ];
    for skill in skills {
        let mut description = skill.description.trim();
        if description.is_empty() {
            description = &skill.name;
        }
        lines.push(format!(
            "<agent_skill fullPath=\"{}\">{}</agent_skill>",
            escape_prompt_text(&skill.full_path),
            escape_prompt_text(description)
        ));
    }
    lines.push("</available_skills>".into());
    lines.push("</agent_skills>".into());
    (lines.join("\n"), skills.len())
}

// ------------------------------------------------- activation-set carry-over

/// Go `readParentActivatedSkills`: the names the parent conversation last
/// activated, for a child subagent's fallback candidates. Any missing link
/// — no parent id, no such conversation, a read failure — degrades to a
/// pure re-scoring, so the answer is empty rather than an error.
pub fn read_parent_activated_skills(
    store: &crate::history::ConversationFileStore,
    conversation: &crate::history::ConversationFile,
) -> Vec<String> {
    let parent_id = conversation.parent_conversation_id.trim();
    if parent_id.is_empty() {
        return Vec::new();
    }
    store
        .load(parent_id)
        .ok()
        .flatten()
        .map(|parent| parent.last_activated_skills)
        .unwrap_or_default()
}

/// Go `writeActivatedSkillsToConversation`: this turn's activated names go
/// back onto the conversation, in memory and in the persisted metadata, so
/// a later subagent can read them. The write is best-effort — the field is
/// not part of the model-visible history, so a failure must not break the
/// compile; the error is simply dropped.
pub fn write_activated_skills_to_conversation(
    store: &crate::history::ConversationFileStore,
    conversation: &mut crate::history::ConversationFile,
    names: Vec<String>,
) {
    let conversation_id = conversation.conversation_id.trim().to_owned();
    if conversation_id.is_empty() {
        return;
    }
    conversation.last_activated_skills = names.clone();
    let snapshot = names;
    let _ = store.update_meta(&conversation_id, |conversation| {
        conversation.last_activated_skills = snapshot.clone();
        Ok(())
    });
}

// ------------------------------------------- sparse-activation orchestration

/// Go `buildActivatedSkillsPromptSectionForWorkspaceExcluding`: the skills
/// the turn is told about, picked by the activation chain. Without an
/// activator everything scanned is injected; with one the always-on skill,
/// the explicitly named ones and the best BM25 matches survive. A subagent
/// conversation re-scores with its parent's last activated set as fallback
/// candidates; any other conversation's own set is written back best-effort
/// for later subagents to read. The answer is the section and how many
/// skills it names.
#[allow(clippy::too_many_arguments)]
pub fn build_activated_skills_section(
    store: &crate::history::ConversationFileStore,
    home: Option<&std::path::Path>,
    workspace_root: &str,
    legacy_root: &str,
    settings: &crate::skill_multisource::ScanSettings,
    activator: Option<&crate::skill_activator::SkillActivator>,
    query: &str,
    conversation: Option<&mut crate::history::ConversationFile>,
    excluded_paths: &std::collections::HashSet<String>,
) -> (String, usize) {
    use crate::skill_multisource::scan_for_workspace;
    let Some(activator) = activator else {
        let skills = scan_for_workspace(home, workspace_root, legacy_root, settings);
        return agent_skills_section(&filter_excluding_paths(skills, excluded_paths));
    };
    let is_child = conversation
        .as_ref()
        .is_some_and(|conversation| !conversation.subagent_type_name.trim().is_empty());
    let parent_activated = match &conversation {
        Some(reference) if is_child => read_parent_activated_skills(store, reference),
        _ => Vec::new(),
    };
    let skills = scan_for_workspace(home, workspace_root, legacy_root, settings);
    let activated = activator.activate(skills, query, &parent_activated, excluded_paths);
    if activated.is_empty() {
        return (String::new(), 0);
    }
    if !is_child
        && let Some(conversation) = conversation
        && !conversation.conversation_id.trim().is_empty()
    {
        let names = activated.iter().map(|skill| skill.name.clone()).collect();
        write_activated_skills_to_conversation(store, conversation, names);
    }
    agent_skills_section(&activated)
}
