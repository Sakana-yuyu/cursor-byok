//! The record of which codebases and files the local index knows, kept in
//! `<root>/index.json` (Go `codebase_index_store.go`).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::history::Timestamp;
use crate::history::store::write_atomic;
use crate::history::wire::indent;

pub const STATUS_READY: &str = "ready";
pub const FILE_STAGE: &str = "indexed";
pub const EVENT_KIND_REGISTER: &str = "register";
pub const MAX_PERSISTED_EVENTS: usize = 2000;
pub const SOURCE_REPOSITORY_SERVICE: &str = "repository_service";
pub const SYNC_COMPLETED: &str = "sync_completed";
pub const COPY_COMPLETED: &str = "copy_completed";

fn empty(value: &str) -> bool {
    value.is_empty()
}
fn not(value: &bool) -> bool {
    !*value
}
fn zero_i32(value: &i32) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileRecord {
    pub workspace_relative_path: String,
    #[serde(skip_serializing_if = "empty")]
    pub content_hash: String,
    pub stage: String,
    #[serde(skip_serializing_if = "zero_i32")]
    pub order: i32,
    #[serde(skip_serializing_if = "zero_i32")]
    pub node_count: i32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepositoryState {
    pub codebase_id: String,
    #[serde(skip_serializing_if = "empty")]
    pub repo: String,
    #[serde(skip_serializing_if = "empty")]
    pub target_dir: String,
    pub status: String,
    #[serde(skip_serializing_if = "empty")]
    pub copy_status: String,
    #[serde(skip_serializing_if = "empty")]
    pub sync_status: String,
    #[serde(skip_serializing_if = "empty")]
    pub copy_task_handle: String,
    #[serde(skip_serializing_if = "empty")]
    pub path_key_hash: String,
    pub source: String,
    pub last_handshake_at: Timestamp,
    pub last_sync_at: Timestamp,
    pub last_copy_status_at: Timestamp,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexRecord {
    pub index_id: String,
    #[serde(skip_serializing_if = "empty")]
    pub repo: String,
    #[serde(skip_serializing_if = "empty")]
    pub target_dir: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    pub status: String,
    #[serde(skip_serializing_if = "empty")]
    pub source: String,
    #[serde(skip_serializing_if = "not")]
    pub dependencies_ready: bool,
    #[serde(skip_serializing_if = "not")]
    pub topo_sort_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_state: Option<RepositoryState>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub registered_files: BTreeMap<String, FileRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventRecord {
    pub id: i64,
    pub index_id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "empty")]
    pub req_uuid: String,
    pub file: FileRecord,
    pub at: Timestamp,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct State {
    schema_version: i64,
    indexes: BTreeMap<String, IndexRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    events: Vec<EventRecord>,
}

impl Default for State {
    fn default() -> Self {
        State {
            schema_version: 1,
            indexes: BTreeMap::new(),
            events: Vec::new(),
        }
    }
}

/// A wish to be told when files of an index are registered.
pub struct Subscription {
    pub index_id: String,
    pub subscriber_id: String,
    pub signal: mpsc::Receiver<()>,
}

struct Inner {
    loaded: bool,
    next_event_id: i64,
    state: State,
    subscribers: HashMap<String, HashMap<String, mpsc::Sender<()>>>,
}

pub struct CodebaseIndexStore {
    root: PathBuf,
    path: PathBuf,
    inner: Mutex<Inner>,
}

fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .map(|v| v.trim())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn first_non_zero(values: &[Timestamp]) -> Timestamp {
    values
        .iter()
        .find(|v| !v.is_zero())
        .map(|v| Timestamp(v.0.to_offset(time::UtcOffset::UTC)))
        .unwrap_or_default()
}

fn merge_state(
    existing: Option<RepositoryState>,
    next: &RepositoryState,
    now: Timestamp,
) -> RepositoryState {
    let mut merged = existing.unwrap_or_default();
    let pick = |a: &str, b: &str| first_non_empty(&[a, b]).to_owned();
    merged.codebase_id = pick(&next.codebase_id, &merged.codebase_id);
    merged.repo = pick(&next.repo, &merged.repo);
    merged.target_dir = pick(&next.target_dir, &merged.target_dir);
    merged.status = first_non_empty(&[&next.status, &merged.status, STATUS_READY]).to_owned();
    merged.copy_status = pick(&next.copy_status, &merged.copy_status);
    merged.sync_status = pick(&next.sync_status, &merged.sync_status);
    merged.copy_task_handle = pick(&next.copy_task_handle, &merged.copy_task_handle);
    merged.path_key_hash = pick(&next.path_key_hash, &merged.path_key_hash);
    merged.source =
        first_non_empty(&[&next.source, &merged.source, SOURCE_REPOSITORY_SERVICE]).to_owned();
    merged.last_handshake_at = first_non_zero(&[next.last_handshake_at, merged.last_handshake_at]);
    merged.last_sync_at = first_non_zero(&[next.last_sync_at, merged.last_sync_at]);
    merged.last_copy_status_at =
        first_non_zero(&[next.last_copy_status_at, merged.last_copy_status_at]);
    merged.created_at = first_non_zero(&[merged.created_at, next.created_at, now]);
    merged.updated_at = now;
    merged
}

/// The id of an index from what it covers: stable for the same repository,
/// folder and files, in any order.
pub fn stable_index_id(repo: &str, target_dir: &str, files: &[String]) -> String {
    let mut parts: Vec<String> = [repo, target_dir]
        .into_iter()
        .map(str::to_owned)
        .chain(files.iter().cloned())
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return "idx_local".into();
    }
    parts.sort();
    let sum = Sha256::digest(parts.join("\0").as_bytes());
    format!("idx_{}", &hex::encode(sum)[..24])
}

/// The hash of a file's content; empty content has none.
pub fn content_hash(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    hex::encode(Sha256::digest(content.as_bytes()))
}

impl CodebaseIndexStore {
    pub fn new(root: &str) -> Self {
        let root = if root.trim().is_empty() {
            "codebase-index"
        } else {
            root.trim()
        };
        CodebaseIndexStore {
            root: PathBuf::from(root),
            path: PathBuf::from(root).join("index.json"),
            inner: Mutex::new(Inner {
                loaded: false,
                next_event_id: 0,
                state: State::default(),
                subscribers: HashMap::new(),
            }),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Inner>, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.loaded {
            self.load(&mut inner)?;
        }
        Ok(inner)
    }

    fn load(&self, inner: &mut Inner) -> Result<(), String> {
        let mut state = State::default();
        match std::fs::read(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                inner.state = state;
                inner.next_event_id = 1;
                inner.loaded = true;
                return Ok(());
            }
            Err(e) => return Err(e.to_string()),
            Ok(data) if !data.is_empty() => {
                state = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
            }
            Ok(_) => {}
        }
        if state.schema_version <= 0 {
            state.schema_version = 1;
        }
        let max_event = state.events.iter().map(|e| e.id).max().unwrap_or(0).max(0);
        inner.state = state;
        inner.next_event_id = max_event + 1;
        inner.loaded = true;
        Ok(())
    }

    fn save(&self, inner: &Inner) -> Result<(), String> {
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let body = serde_json::to_string(&inner.state).map_err(|e| e.to_string())?;
        write_atomic(&self.path, indent(&body).as_bytes()).map_err(|e| e.to_string())
    }

    /// Makes sure an index exists and is ready, taking over what the record
    /// brings.
    pub fn ensure_indexed(&self, mut record: IndexRecord) -> Result<IndexRecord, String> {
        let mut inner = self.lock()?;
        let now = Timestamp::now();
        let mut index_id = record.index_id.trim().to_owned();
        if index_id.is_empty() {
            index_id = stable_index_id(&record.repo, &record.target_dir, &record.files);
        }
        if let Some(mut existing) = inner.state.indexes.get(&index_id).cloned() {
            existing.repo = first_non_empty(&[&record.repo, &existing.repo]).to_owned();
            existing.target_dir =
                first_non_empty(&[&record.target_dir, &existing.target_dir]).to_owned();
            if !record.files.is_empty() {
                existing.files = record.files.clone();
            }
            if !record.source.trim().is_empty() {
                existing.source = record.source.trim().to_owned();
            }
            if let Some(next) = &record.repository_state {
                existing.repository_state =
                    Some(merge_state(existing.repository_state.take(), next, now));
            }
            existing.status = STATUS_READY.into();
            existing.updated_at = now;
            inner.state.indexes.insert(index_id, existing.clone());
            self.save(&inner)?;
            return Ok(existing);
        }
        record.index_id = index_id.clone();
        record.status = STATUS_READY.into();
        record.source = record.source.trim().to_owned();
        record.created_at = now;
        record.updated_at = now;
        if let Some(next) = record.repository_state.take() {
            record.repository_state = Some(merge_state(None, &next, now));
        }
        record.registered_files = BTreeMap::new();
        inner.state.indexes.insert(index_id, record.clone());
        self.save(&inner)?;
        Ok(record)
    }

    pub fn ensure_repository_indexed(
        &self,
        mut state: RepositoryState,
    ) -> Result<IndexRecord, String> {
        let codebase_id = state.codebase_id.trim().to_owned();
        if codebase_id.is_empty() {
            return Err("codebase_id is required".into());
        }
        state.codebase_id = codebase_id.clone();
        state.source = SOURCE_REPOSITORY_SERVICE.into();
        if state.status.trim().is_empty() {
            state.status = STATUS_READY.into();
        }
        self.ensure_indexed(IndexRecord {
            index_id: codebase_id,
            repo: state.repo.trim().to_owned(),
            target_dir: state.target_dir.trim().to_owned(),
            source: SOURCE_REPOSITORY_SERVICE.into(),
            repository_state: Some(state),
            ..IndexRecord::default()
        })
    }

    pub fn mark_repository_sync_complete(
        &self,
        codebase_id: &str,
        path_key_hash: &str,
    ) -> Result<(), String> {
        self.ensure_repository_indexed(RepositoryState {
            codebase_id: codebase_id.trim().into(),
            status: STATUS_READY.into(),
            sync_status: SYNC_COMPLETED.into(),
            path_key_hash: path_key_hash.trim().into(),
            last_sync_at: Timestamp::now(),
            ..RepositoryState::default()
        })
        .map(|_| ())
    }

    pub fn mark_repository_copy_complete(
        &self,
        codebase_id: &str,
        copy_task_handle: &str,
    ) -> Result<(), String> {
        self.ensure_repository_indexed(RepositoryState {
            codebase_id: codebase_id.trim().into(),
            status: STATUS_READY.into(),
            copy_status: COPY_COMPLETED.into(),
            copy_task_handle: copy_task_handle.trim().into(),
            last_copy_status_at: Timestamp::now(),
            ..RepositoryState::default()
        })
        .map(|_| ())
    }

    /// Records a file of an index; its first call fixes the creation time and
    /// the position, later ones keep them.
    pub fn register_file(
        &self,
        index_id: &str,
        req_uuid: &str,
        mut file: FileRecord,
    ) -> Result<(FileRecord, EventRecord), String> {
        let mut inner = self.lock()?;
        let index_id = index_id.trim().to_owned();
        if index_id.is_empty() {
            return Err("index_id is required".into());
        }
        let now = Timestamp::now();
        let mut record = inner
            .state
            .indexes
            .get(&index_id)
            .cloned()
            .unwrap_or_else(|| IndexRecord {
                index_id: index_id.clone(),
                status: STATUS_READY.into(),
                created_at: now,
                updated_at: now,
                ..IndexRecord::default()
            });
        let path = file.workspace_relative_path.trim().to_owned();
        if path.is_empty() {
            return Err("workspace_relative_path is required".into());
        }
        let current = record.registered_files.get(&path).cloned();
        file.created_at = current.as_ref().map_or(now, |c| c.created_at);
        file.workspace_relative_path = path.clone();
        if file.stage.trim().is_empty() {
            file.stage = FILE_STAGE.into();
        }
        if file.order == 0 {
            file.order = match &current {
                Some(c) if c.order != 0 => c.order,
                _ => (record.registered_files.len() + 1) as i32,
            };
        }
        file.updated_at = now;
        record.registered_files.insert(path, file.clone());
        record.status = STATUS_READY.into();
        record.updated_at = now;
        inner.state.indexes.insert(index_id.clone(), record);
        if inner.next_event_id <= 0 {
            inner.next_event_id = 1;
        }
        let event = EventRecord {
            id: inner.next_event_id,
            index_id: index_id.clone(),
            kind: EVENT_KIND_REGISTER.into(),
            req_uuid: req_uuid.trim().into(),
            file: file.clone(),
            at: now,
        };
        inner.next_event_id += 1;
        inner.state.events.push(event.clone());
        let extra = inner
            .state
            .events
            .len()
            .saturating_sub(MAX_PERSISTED_EVENTS);
        if extra > 0 {
            inner.state.events.drain(..extra);
        }
        self.save(&inner)?;
        if let Some(subscribers) = inner.subscribers.get(&index_id) {
            for signal in subscribers.values() {
                let _ = signal.try_send(());
            }
        }
        Ok((file, event))
    }

    /// The files of an index in the order they were given.
    pub fn list_files(&self, index_id: &str) -> Result<Vec<FileRecord>, String> {
        let inner = self.lock()?;
        let Some(record) = inner.state.indexes.get(index_id.trim()) else {
            return Ok(Vec::new());
        };
        let mut files: Vec<FileRecord> = record.registered_files.values().cloned().collect();
        files.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then_with(|| a.workspace_relative_path.cmp(&b.workspace_relative_path))
        });
        Ok(files)
    }

    /// The registrations of an index after an event id.
    pub fn list_events(&self, index_id: &str, after: i64) -> Result<Vec<EventRecord>, String> {
        let inner = self.lock()?;
        let index_id = index_id.trim();
        if index_id.is_empty() {
            return Err("index_id is required".into());
        }
        Ok(inner
            .state
            .events
            .iter()
            .filter(|e| e.id > after && e.index_id == index_id)
            .cloned()
            .collect())
    }

    /// Asks to be told about new registrations; the signal holds at most one
    /// notice.
    pub fn subscribe(&self, index_id: &str) -> Result<Subscription, String> {
        let mut inner = self.lock()?;
        let index_id = index_id.trim().to_owned();
        if index_id.is_empty() {
            return Err("index_id is required".into());
        }
        let subscriber_id = crate::user_rules::new_id();
        let (sender, receiver) = mpsc::channel(1);
        inner
            .subscribers
            .entry(index_id.clone())
            .or_default()
            .insert(subscriber_id.clone(), sender);
        Ok(Subscription {
            index_id,
            subscriber_id,
            signal: receiver,
        })
    }

    pub fn unsubscribe(&self, subscription: &Subscription) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (index_id, subscriber_id) = (
            subscription.index_id.trim(),
            subscription.subscriber_id.trim(),
        );
        if index_id.is_empty() || subscriber_id.is_empty() {
            return;
        }
        if let Some(by_index) = inner.subscribers.get_mut(index_id) {
            by_index.remove(subscriber_id);
            if by_index.is_empty() {
                inner.subscribers.remove(index_id);
            }
        }
    }

    pub fn mark_dependencies_ready(&self, index_id: &str) -> Result<(), String> {
        self.update_index(index_id, |record| record.dependencies_ready = true)
    }

    pub fn mark_topo_sort_ready(&self, index_id: &str) -> Result<(), String> {
        self.update_index(index_id, |record| record.topo_sort_ready = true)
    }

    fn update_index(
        &self,
        index_id: &str,
        update: impl FnOnce(&mut IndexRecord),
    ) -> Result<(), String> {
        let mut inner = self.lock()?;
        let index_id = index_id.trim().to_owned();
        if index_id.is_empty() {
            return Err("index_id is required".into());
        }
        let now = Timestamp::now();
        let mut record = inner
            .state
            .indexes
            .get(&index_id)
            .cloned()
            .unwrap_or_else(|| IndexRecord {
                index_id: index_id.clone(),
                status: STATUS_READY.into(),
                created_at: now,
                ..IndexRecord::default()
            });
        update(&mut record);
        record.status = STATUS_READY.into();
        record.updated_at = now;
        inner.state.indexes.insert(index_id, record);
        self.save(&inner)
    }
}
