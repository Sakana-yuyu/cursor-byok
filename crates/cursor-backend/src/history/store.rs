//! Conversations as two JSON files each, `state.json` and `context.json`, under
//! a history directory (Go `backend/forwarder/file_store.go`).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cursor_proto::agent::v1::AgentMode;
use serde::{Deserialize, Serialize};

use super::wire::{self, Timestamp};
use super::{ConversationFile, HistoryEntry, SCHEMA_VERSION, state, transcript};

const STATE_FILE: &str = "state.json";
const CONTEXT_FILE: &str = "context.json";
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("conversation_id is required")]
    NoConversationId,
    #[error("conversation_id must not contain path separators")]
    BadConversationId,
    #[error("unsupported mode alias: {0}")]
    Mode(&'static str),
    #[error("{0}")]
    Entry(String),
    #[error("timeout acquiring history lock {0:?}")]
    LockTimeout(PathBuf),
    #[error("{action}: {source}")]
    Io {
        action: &'static str,
        source: io::Error,
    },
    #[error("marshal json: {0}")]
    Json(#[from] serde_json::Error),
}

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> StoreError {
    move |source| StoreError::Io { action, source }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct ContextFile {
    schema_version: i64,
    conversation_id: String,
    version: i64,
    updated_at: Timestamp,
    /// Go writes `null` for no entries.
    items: Option<Vec<HistoryEntry>>,
}

/// Reads and writes conversations. Every operation holds the conversation's
/// lock, against other threads and other processes. All of it blocks.
#[derive(Clone, Debug)]
pub struct ConversationFileStore {
    root: PathBuf,
}

impl ConversationFileStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Makes sure the conversation exists. An existing one keeps its metadata,
    /// taking `mode` only if it has none.
    pub fn create(
        &self,
        conversation_id: &str,
        mode: AgentMode,
    ) -> Result<ConversationFile, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let mut conversation =
                read(directory, id)?.unwrap_or_else(|| ConversationFile::new(id));
            if conversation.mode.trim().is_empty() {
                conversation.mode = mode_alias(mode)?.into();
            }
            conversation.derive_loop_state();
            write(directory, id, &mut conversation)?;
            Ok(conversation)
        })
    }

    pub fn load(&self, conversation_id: &str) -> Result<Option<ConversationFile>, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| read(directory, id))
    }

    /// Appends events, creating the conversation if need be. Returns it, and the
    /// entries as numbered.
    pub fn append(
        &self,
        conversation_id: &str,
        entries: Vec<HistoryEntry>,
    ) -> Result<(Option<ConversationFile>, Vec<HistoryEntry>), StoreError> {
        if entries.is_empty() {
            return Ok((self.load(conversation_id)?, Vec::new()));
        }
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let mut conversation = match read(directory, id)? {
                Some(conversation) => conversation,
                None => {
                    let mut conversation = ConversationFile::new(id);
                    conversation.mode = mode_alias(AgentMode::Agent)?.into();
                    conversation
                }
            };
            let added = conversation.append(entries);
            conversation.derive_loop_state();
            write(directory, id, &mut conversation)?;
            Ok((Some(conversation), added))
        })
    }

    /// Lets `build` look at an existing conversation and decide what to append,
    /// all under the lock. Nothing is written when it returns nothing. With
    /// `keep_times` the conversation does not count as touched.
    pub fn append_if(
        &self,
        conversation_id: &str,
        keep_times: bool,
        build: impl FnOnce(&ConversationFile) -> Vec<HistoryEntry>,
    ) -> Result<bool, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let Some(mut conversation) = read(directory, id)? else {
                return Ok(false);
            };
            let mut entries = build(&conversation);
            if entries.is_empty() {
                return Ok(false);
            }
            let (created_at, updated_at) = (conversation.created_at, conversation.updated_at);
            if keep_times {
                for entry in &mut entries {
                    if entry.created_at.is_zero() {
                        entry.created_at = updated_at;
                    }
                }
            }
            conversation.append(entries);
            if keep_times {
                conversation.created_at = created_at;
                conversation.updated_at = updated_at;
            }
            conversation.derive_loop_state();
            write(directory, id, &mut conversation)?;
            Ok(true)
        })
    }

    /// Takes `source`'s metadata and appends `entries`, renumbered.
    pub fn save_with_entries(
        &self,
        conversation_id: &str,
        source: Option<&ConversationFile>,
        entries: Vec<HistoryEntry>,
    ) -> Result<ConversationFile, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let mut conversation =
                read(directory, id)?.unwrap_or_else(|| ConversationFile::new(id));
            if let Some(source) = source {
                conversation.merge_metadata(source);
            }
            conversation.append(renumbered(entries));
            conversation.derive_loop_state();
            write(directory, id, &mut conversation)?;
            Ok(conversation)
        })
    }

    /// Changes `state.json` only.
    pub fn update_meta(
        &self,
        conversation_id: &str,
        update: impl FnOnce(&mut ConversationFile) -> Result<(), StoreError>,
    ) -> Result<ConversationFile, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let mut conversation =
                read(directory, id)?.unwrap_or_else(|| ConversationFile::new(id));
            update(&mut conversation)?;
            write_meta(directory, id, &mut conversation)?;
            Ok(conversation)
        })
    }

    /// Replaces the whole history with `entries`, renumbered from 1.
    pub fn replace_entries(
        &self,
        conversation_id: &str,
        entries: Vec<HistoryEntry>,
        update: impl FnOnce(&mut ConversationFile) -> Result<(), StoreError>,
    ) -> Result<ConversationFile, StoreError> {
        let id = validate(conversation_id)?;
        self.locked(id, |directory| {
            let mut conversation =
                read(directory, id)?.unwrap_or_else(|| ConversationFile::new(id));
            conversation.entries.clear();
            conversation.next_entry_seq = 1;
            conversation.next_turn_seq = 1;
            conversation.append(renumbered(entries));
            update(&mut conversation)?;
            conversation.derive_loop_state();
            write(directory, id, &mut conversation)?;
            Ok(conversation)
        })
    }

    /// The conversations that have a `state.json`, sorted.
    pub fn list_ids(&self) -> Result<Vec<String>, StoreError> {
        let scan = io_error("scan history directory");
        let directory = match fs::read_dir(&self.root) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(scan(error)),
        };
        let mut ids = Vec::new();
        for entry in directory {
            let entry = entry.map_err(io_error("scan history directory"))?;
            let name = entry.file_name().to_string_lossy().trim().to_owned();
            if !name.is_empty()
                && entry.path().is_dir()
                && self
                    .root
                    .join(&name)
                    .join(STATE_FILE)
                    .try_exists()
                    .map_err(io_error("scan history directory"))?
            {
                ids.push(name);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Writes the transcript of every conversation whose transcripts folder is
    /// there, the turn still going included. Best effort: one that fails does
    /// not stop the others.
    pub fn sync_transcripts(&self) {
        let Ok(ids) = self.list_ids() else {
            return;
        };
        for id in ids {
            let Ok(Some(conversation)) = self.load(&id) else {
                continue;
            };
            let folder = &conversation.agent_transcripts_folder;
            if !folder.is_empty() && Path::new(folder).is_dir() {
                let _ = transcript::sync(&id, &conversation, folder, true);
            }
        }
    }

    fn locked<T>(
        &self,
        id: &str,
        work: impl FnOnce(&Path) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        /// One mutex per lock file, for the threads of this process.
        static IN_PROCESS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
            LazyLock::new(Mutex::default);

        let directory = self.root.join(id);
        create_private_directory(&directory).map_err(io_error("create conversation directory"))?;
        let path = directory.join("conversation.lock");
        let mutex = {
            let mut mutexes = IN_PROCESS.lock().unwrap_or_else(PoisonError::into_inner);
            // Forget those nobody holds, so the map does not grow for ever.
            mutexes.retain(|_, mutex| Arc::strong_count(mutex) > 1);
            Arc::clone(mutexes.entry(path.clone()).or_default())
        };
        let _in_process = mutex.lock().unwrap_or_else(PoisonError::into_inner);
        let _file = lock_file(&path)?;
        work(&directory)
    }
}

/// An exclusive lock other processes respect. The system drops it when the file
/// closes, or the process dies.
pub(crate) fn lock_file(path: &Path) -> Result<File, StoreError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    private(&mut options);
    let mut file = options.open(path).map_err(io_error("open history lock"))?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    let mut pause = Duration::from_millis(1);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::Error(error)) => return Err(io_error("lock history lock")(error)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(StoreError::LockTimeout(path.to_owned()));
            }
        }
    }
    // Says who holds it; the Go version reads this to judge a lock stale.
    let owner = format!("pid={}\n", std::process::id());
    file.set_len(0)
        .and_then(|()| file.write_all(owner.as_bytes()))
        .map_err(io_error("write history lock metadata"))?;
    Ok(file)
}

pub(super) fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn private(options: &mut OpenOptions) {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    #[cfg(not(unix))]
    let _ = options;
}

pub(super) fn validate(conversation_id: &str) -> Result<&str, StoreError> {
    let id = conversation_id.trim();
    match id {
        "" => Err(StoreError::NoConversationId),
        // The dots would name the history directory itself or its parent.
        "." | ".." => Err(StoreError::BadConversationId),
        id if id.contains(['/', std::path::MAIN_SEPARATOR]) => Err(StoreError::BadConversationId),
        id => Ok(id),
    }
}

fn mode_alias(mode: AgentMode) -> Result<&'static str, StoreError> {
    match mode {
        AgentMode::Agent => Ok("agent"),
        AgentMode::Ask => Ok("ask"),
        AgentMode::Plan => Ok("plan"),
        AgentMode::Debug => Ok("debug"),
        AgentMode::Multitask => Ok("multitask"),
        other => Err(StoreError::Mode(other.as_str_name())),
    }
}

fn renumbered(mut entries: Vec<HistoryEntry>) -> Vec<HistoryEntry> {
    for entry in &mut entries {
        entry.seq = 0;
    }
    entries
}

/// A file that does not parse is set aside rather than left to block the
/// conversation for good; the client sends enough to rebuild it.
fn parse_or_set_aside<T: Default + for<'de> Deserialize<'de>>(
    path: &Path,
    body: &[u8],
) -> Option<T> {
    // serde would also build a struct out of an array, which Go refuses.
    let parsed = match body.trim_ascii() {
        b"null" => Some(T::default()),
        object if object.starts_with(b"{") => serde_json::from_slice(object).ok(),
        _ => None,
    };
    if parsed.is_none() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut aside = path.as_os_str().to_owned();
        aside.push(format!(".corrupt-{}", now.as_secs()));
        // If this fails, the next write replaces the file anyway.
        let _ = fs::rename(path, aside);
    }
    parsed
}

fn read_optional(path: &Path, action: &'static str) -> Result<Option<Vec<u8>>, StoreError> {
    match fs::read(path) {
        Ok(body) => Ok(Some(body)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(action)(error)),
    }
}

fn read(directory: &Path, id: &str) -> Result<Option<ConversationFile>, StoreError> {
    let state_path = directory.join(STATE_FILE);
    let Some(body) = read_optional(&state_path, "read conversation state")? else {
        return Ok(None);
    };
    let Some(mut conversation) = parse_or_set_aside::<ConversationFile>(&state_path, &body) else {
        return Ok(None);
    };
    let context_path = directory.join(CONTEXT_FILE);
    conversation.entries = read_optional(&context_path, "read conversation context")?
        .and_then(|body| parse_or_set_aside::<ContextFile>(&context_path, &body))
        .and_then(|context| context.items)
        .unwrap_or_default();
    conversation.normalize(id);
    conversation.current_plans = state::clean_plans(&conversation.current_plans);
    Ok(Some(conversation))
}

fn write(
    directory: &Path,
    id: &str,
    conversation: &mut ConversationFile,
) -> Result<(), StoreError> {
    conversation.normalize(id);
    let items = (!conversation.entries.is_empty()).then(|| conversation.entries.clone());
    write_json(
        &directory.join(CONTEXT_FILE),
        &ContextFile {
            schema_version: SCHEMA_VERSION,
            conversation_id: id.to_owned(),
            version: conversation.highest_seq(),
            updated_at: Timestamp::now(),
            items,
        },
    )?;
    write_meta(directory, id, conversation)?;
    // Best effort, as in Go: a transcript that cannot be written does not fail
    // the write of the history it comes from.
    let folder = conversation.agent_transcripts_folder.clone();
    let folder = super::transcripts_folder(&folder);
    if !folder.is_empty() {
        let _ = transcript::sync(id, conversation, &folder, false);
    }
    Ok(())
}

fn write_meta(
    directory: &Path,
    id: &str,
    conversation: &mut ConversationFile,
) -> Result<(), StoreError> {
    let loop_id = conversation.current_loop_id.clone();
    let status = conversation.current_loop_status.clone();
    let request_id = conversation.current_request_id.clone();
    let turn_seq = conversation.current_turn_seq;
    conversation.normalize(id);
    // What the caller set stands over what the entries suggest.
    if !status.trim().is_empty()
        && (request_id.trim().is_empty() || conversation.has_entry_of(&request_id, turn_seq))
    {
        conversation.current_loop_id = loop_id;
        conversation.current_loop_status = status;
        conversation.current_request_id = request_id;
        conversation.current_turn_seq = turn_seq;
    }
    state::refresh(conversation)?;
    write_json(&directory.join(STATE_FILE), conversation)
}

/// Writes a sibling file and renames it over `path`, so readers never see half.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), StoreError> {
    let mut body = wire::indent(&serde_json::to_string(value)?);
    body.push('\n');
    write_atomic(path, body.as_bytes())
}

/// Writes `body` to a sibling file and renames it over `path`.
pub(crate) fn write_atomic(path: &Path, body: &[u8]) -> Result<(), StoreError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp-{}-{nanos}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    private(&mut options);
    let written = options
        .open(&temporary)
        .and_then(|mut file| file.write_all(body))
        .map_err(io_error("write temp file"))
        .and_then(|()| rename(&temporary, path).map_err(io_error("rename temp file")));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(io_error("sync directory"))?;
    }
    Ok(())
}

/// Windows refuses to replace a file someone has open, so try for a while.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let attempts = if cfg!(windows) { 12 } else { 1 };
    let mut pause = Duration::from_millis(10);
    let mut tried = 1;
    loop {
        match fs::rename(from, to) {
            Err(error) if tried < attempts && error.kind() != io::ErrorKind::NotFound => {
                std::thread::sleep(pause);
                if pause < Duration::from_millis(200) {
                    pause *= 2;
                }
                tried += 1;
            }
            result => return result,
        }
    }
}
