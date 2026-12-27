//! The shared rules the user keeps as markdown files in the backend's
//! configuration folder (Go `user_rules.go`, without the RPC handlers).

use std::collections::{BTreeMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const EXTENSION: &str = ".md";

/// One rule file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub title: String,
    pub filename: String,
    pub full_path: PathBuf,
    pub knowledge: String,
    pub created_at: String,
    pub modified_at: SystemTime,
    pub content_hash: String,
}

/// Files with the same content; the first by file name is the one that counts.
struct Group {
    content_hash: String,
    canonical: Record,
    members: Vec<Record>,
}

pub struct UserRuleStore {
    root: String,
    lock: Mutex<()>,
}

/// What is put into the system prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSection {
    pub text: String,
    pub total_files: usize,
    pub visible_rules: usize,
}

/// A fresh random id in the form of a version 4 UUID.
pub fn new_id() -> String {
    let state = std::collections::hash_map::RandomState::new();
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        let mut hasher = state.build_hasher();
        hasher.write_u128(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn hash(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// The id of a rule from what the caller gave: no folders, no `..`.
pub fn normalize_id(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    let id = id.strip_suffix(EXTENSION).unwrap_or(id);
    if id.is_empty() {
        return Err("user rule id is required".into());
    }
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(format!("invalid user rule id {raw:?}"));
    }
    Ok(id.to_owned())
}

/// Escapes what could close or open a tag in the prompt.
pub fn escape_prompt_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn non_canonical(records: &[Record]) -> Vec<Record> {
    records.iter().skip(1).cloned().collect()
}

fn build_groups(records: Vec<Record>) -> Vec<Group> {
    let mut by_hash: BTreeMap<String, Vec<Record>> = BTreeMap::new();
    for record in records {
        by_hash
            .entry(record.content_hash.clone())
            .or_default()
            .push(record);
    }
    let mut groups: Vec<Group> = by_hash
        .into_iter()
        .map(|(content_hash, mut members)| {
            members.sort_by(|a, b| a.filename.cmp(&b.filename));
            Group {
                content_hash,
                canonical: members[0].clone(),
                members,
            }
        })
        .collect();
    groups.sort_by(|a, b| a.canonical.filename.cmp(&b.canonical.filename));
    groups
}

fn group_index(groups: &[Group], content_hash: &str) -> Option<usize> {
    groups.iter().position(|g| g.content_hash == content_hash)
}

fn without_ids(group: &Group, excluded: &HashSet<&str>) -> Vec<Record> {
    group
        .members
        .iter()
        .filter(|r| !excluded.contains(r.id.as_str()))
        .cloned()
        .collect()
}

impl UserRuleStore {
    pub fn new(root: &str) -> Self {
        UserRuleStore {
            root: root.trim().to_owned(),
            lock: Mutex::new(()),
        }
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The rules, newest first.
    pub fn list(&self) -> Result<Vec<Record>, String> {
        let _guard = self.guard();
        let mut records: Vec<Record> = self.groups()?.into_iter().map(|g| g.canonical).collect();
        records.sort_by(|a, b| {
            b.modified_at
                .cmp(&a.modified_at)
                .then_with(|| a.filename.cmp(&b.filename))
        });
        Ok(records)
    }

    /// Adds a rule unless one with the same content exists; `id` makes the
    /// name of the new file.
    pub fn add(&self, knowledge: &str, id: impl FnOnce() -> String) -> Result<Record, String> {
        if knowledge.trim().is_empty() {
            return Err("knowledge is required".into());
        }
        let _guard = self.guard();
        let groups = self.groups()?;
        let content_hash = hash(knowledge.as_bytes());
        if let Some(index) = group_index(&groups, &content_hash) {
            self.remove_files(&non_canonical(&groups[index].members))?;
            return Ok(groups[index].canonical.clone());
        }
        let id = id();
        self.write(&id, knowledge)?;
        self.load(&id)
    }

    /// Changes a rule; `None` when it does not exist.
    pub fn update(&self, id: &str, knowledge: &str) -> Result<Option<Record>, String> {
        if knowledge.trim().is_empty() {
            return Err("knowledge is required".into());
        }
        let id = normalize_id(id)?;
        let _guard = self.guard();
        let current = match self.load(&id) {
            Ok(record) => record,
            Err(_) if !self.rule_path(&id).exists() => return Ok(None),
            Err(error) => return Err(error),
        };
        let groups = self.groups()?;
        let current_index = group_index(&groups, &current.content_hash);
        let target_hash = hash(knowledge.as_bytes());
        let target_index = group_index(&groups, &target_hash);
        let own: HashSet<&str> = [current.id.as_str()].into();

        if target_index.is_some()
            && groups[target_index.unwrap()].content_hash == current.content_hash
        {
            if let Some(index) = current_index {
                self.remove_files(&non_canonical(&groups[index].members))?;
                return Ok(Some(groups[index].canonical.clone()));
            }
            return Ok(Some(current));
        }
        if let Some(target) = target_index {
            if let Some(index) = current_index {
                let rest = without_ids(&groups[index], &own);
                self.remove_files(&non_canonical(&rest))?;
            }
            self.remove_files(&non_canonical(&groups[target].members))?;
            self.remove_files(std::slice::from_ref(&current))?;
            return Ok(Some(groups[target].canonical.clone()));
        }
        self.write(&current.id, knowledge)?;
        if let Some(index) = current_index {
            let rest = without_ids(&groups[index], &own);
            self.remove_files(&non_canonical(&rest))?;
        }
        self.load(&current.id).map(Some)
    }

    /// Removes a rule and every copy of its content.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let id = normalize_id(id)?;
        let _guard = self.guard();
        let record = match self.load(&id) {
            Ok(record) => record,
            Err(_) if !self.rule_path(&id).exists() => return Ok(()),
            Err(error) => return Err(error),
        };
        let groups = self.groups()?;
        match group_index(&groups, &record.content_hash) {
            None => self.remove_files(&[record]),
            Some(index) => self.remove_files(&groups[index].members),
        }
    }

    /// The prompt text of all rules, ordered by file name.
    pub fn system_prompt_section(&self) -> Result<PromptSection, String> {
        let _guard = self.guard();
        let groups = self.groups()?;
        if groups.is_empty() {
            return Ok(PromptSection {
                text: String::new(),
                total_files: 0,
                visible_rules: 0,
            });
        }
        let total_files = groups.iter().map(|g| g.members.len()).sum();
        let mut records: Vec<Record> = groups.into_iter().map(|g| g.canonical).collect();
        records.sort_by(|a, b| a.filename.cmp(&b.filename));
        let mut lines = vec![
            "<shared_user_rules description=\"These shared local rules are loaded from the backend configuration directory and apply to every local conversation. Follow them when relevant.\">"
                .to_owned(),
        ];
        let mut visible = 0;
        for record in &records {
            if record.knowledge.trim().is_empty() {
                continue;
            }
            lines.push(format!(
                "<rule file=\"{}\">",
                escape_prompt_text(&record.filename)
            ));
            lines.push(escape_prompt_text(&record.knowledge));
            lines.push("</rule>".into());
            visible += 1;
        }
        if visible == 0 {
            return Ok(PromptSection {
                text: String::new(),
                total_files,
                visible_rules: 0,
            });
        }
        lines.push("</shared_user_rules>".into());
        Ok(PromptSection {
            text: lines.join("\n"),
            total_files,
            visible_rules: visible,
        })
    }

    fn groups(&self) -> Result<Vec<Group>, String> {
        Ok(build_groups(self.scan()?))
    }

    fn ensure_root(&self) -> Result<(), String> {
        if self.root.is_empty() {
            return Err("user rules root is empty".into());
        }
        std::fs::create_dir_all(&self.root).map_err(|e| format!("create user rules root: {e}"))
    }

    fn scan(&self) -> Result<Vec<Record>, String> {
        self.ensure_root()?;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("read shared user rules directory: {e}")),
        };
        let mut records = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir || path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if let Ok(record) = read_rule(&path) {
                records.push(record);
            }
        }
        Ok(records)
    }

    fn rule_path(&self, id: &str) -> PathBuf {
        Path::new(&self.root).join(format!("{id}{EXTENSION}"))
    }

    fn load(&self, id: &str) -> Result<Record, String> {
        read_rule(&self.rule_path(id))
    }

    fn write(&self, id: &str, knowledge: &str) -> Result<(), String> {
        let id = normalize_id(id)?;
        if knowledge.trim().is_empty() {
            return Err("knowledge is required".into());
        }
        self.ensure_root()?;
        let path = self.rule_path(&id);
        let mut temp = path.clone().into_os_string();
        temp.push(".tmp");
        std::fs::write(&temp, knowledge)
            .map_err(|e| format!("write temp shared user rule: {e}"))?;
        std::fs::rename(&temp, &path).map_err(|e| format!("rename shared user rule file: {e}"))
    }

    fn remove_files(&self, records: &[Record]) -> Result<(), String> {
        for record in records {
            let path = if record.full_path.as_os_str().is_empty() {
                self.rule_path(&record.id)
            } else {
                record.full_path.clone()
            };
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("remove shared user rule {:?}: {e}", record.id)),
            }
        }
        Ok(())
    }
}

fn read_rule(path: &Path) -> Result<Record, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&data).into_owned();
    if text.trim().is_empty() {
        return Err("shared user rule file is empty".into());
    }
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let stem = filename.strip_suffix(EXTENSION).unwrap_or(&filename);
    let id = normalize_id(stem)?;
    let created_at = OffsetDateTime::from(modified)
        .format(&Rfc3339)
        .unwrap_or_default();
    Ok(Record {
        title: id.clone(),
        id,
        filename,
        full_path: path.to_owned(),
        knowledge: text,
        created_at,
        modified_at: modified,
        content_hash: hash(&data),
    })
}
