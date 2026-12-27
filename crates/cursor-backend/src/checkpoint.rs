//! Getting the blobs a checkpoint refers to to the client before the
//! checkpoint is told (Go `blob_sync.go`).
//!
//! A checkpoint names blobs by id. The client keeps them, and a checkpoint is
//! only sent once every blob it names is known to be there. What is known to
//! be there is remembered per conversation; the rest is written first, and
//! the checkpoint waits for the answers.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use crate::cancel::{DEFAULT_TERMINAL_MESSAGE, first_non_empty};
use crate::turn::PendingCompletion;

/// How long the client has to answer the blob writes.
pub const BLOB_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a conversation's confirmed blobs are remembered without use.
pub const BLOB_CACHE_IDLE_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// How many conversations' confirmed blobs are remembered.
pub const BLOB_CACHE_MAX_CONVERSATIONS: usize = 256;

/// What is done once the checkpoint has been sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TerminalAction {
    #[default]
    None,
    /// The turn is finished.
    Complete(Box<PendingCompletion>),
    /// The turn is cancelled, with this message.
    Cancel(String),
}

impl TerminalAction {
    pub fn completion(completion: Option<&PendingCompletion>) -> Self {
        completion.map_or(Self::None, |c| Self::Complete(Box::new(c.clone())))
    }

    pub fn cancellation(message: &str) -> Self {
        Self::Cancel(first_non_empty([message, DEFAULT_TERMINAL_MESSAGE]).to_owned())
    }

    /// What to do once both have been asked for: a cancel is never undone,
    /// and a later finish replaces an earlier one.
    pub fn merged(current: Self, incoming: Self) -> Self {
        match (&current, &incoming) {
            (_, Self::Cancel(_)) => incoming,
            (Self::Cancel(_), _) => current,
            (_, Self::Complete(_)) => incoming,
            _ => current,
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

struct CacheEntry {
    confirmed: HashSet<Vec<u8>>,
    last_access: SystemTime,
}

/// The blobs the client is known to have, per conversation.
#[derive(Default)]
pub struct BlobCache {
    entries: HashMap<String, CacheEntry>,
}

impl BlobCache {
    /// Whether the client is known to have the blob. Asking counts as use.
    pub fn confirmed(&mut self, conversation_id: &str, key: &[u8], now: SystemTime) -> bool {
        let Some(entry) = self.entries.get_mut(conversation_id.trim()) else {
            return false;
        };
        entry.last_access = now;
        entry.confirmed.contains(key)
    }

    pub fn confirm(&mut self, conversation_id: &str, key: &[u8], now: SystemTime) {
        if key.is_empty() {
            return;
        }
        let entry = self
            .entries
            .entry(conversation_id.trim().to_owned())
            .or_insert_with(|| CacheEntry {
                confirmed: HashSet::new(),
                last_access: now,
            });
        entry.confirmed.insert(key.to_vec());
        entry.last_access = now;
        self.prune(now);
    }

    /// Puts a conversation in the cache as it was last used at `last_access`,
    /// without pruning.
    pub fn insert_at(&mut self, conversation_id: &str, last_access: SystemTime) {
        self.entries.insert(
            conversation_id.trim().to_owned(),
            CacheEntry {
                confirmed: HashSet::new(),
                last_access,
            },
        );
    }

    /// Forgets conversations unused for a while, then the least recently used
    /// beyond the limit.
    pub fn prune(&mut self, now: SystemTime) {
        if let Some(cutoff) = now.checked_sub(BLOB_CACHE_IDLE_TTL) {
            self.entries.retain(|_, entry| entry.last_access >= cutoff);
        }
        while self.entries.len() > BLOB_CACHE_MAX_CONVERSATIONS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(id, entry)| (entry.last_access, (*id).clone()))
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => self.entries.remove(&id),
                None => return,
            };
        }
    }

    pub fn conversations(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.entries.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }
}

/// A checkpoint waiting for its blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publish<S> {
    pub revision: u64,
    pub state: S,
    /// The blobs it names.
    pub required: HashSet<Vec<u8>>,
    pub terminal: TerminalAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Write {
    key: Vec<u8>,
}

/// A blob to send to the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobWrite {
    /// Names the write in the answer.
    pub request_id: u32,
    /// Which of the checkpoint's blobs it is.
    pub index: usize,
}

/// What queueing a checkpoint asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub writes: Vec<BlobWrite>,
    /// The turn is held at its checkpoint until it is sent.
    pub checkpointing: bool,
}

/// What an answer to a blob write leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Not a write that is waiting.
    Unknown,
    /// The client has the blob.
    Stored { key: Vec<u8> },
    /// The client refused a blob the checkpoint does not need any more.
    Refused,
    /// The client refused a blob the checkpoint needs.
    Abandon { cause: String },
}

/// What a blob timeout leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Timeout {
    /// Nothing is waiting any more: see whether the checkpoint can go.
    Check,
    Abandon {
        cause: String,
    },
}

/// The checkpoint a stream is trying to send, and the blob writes it waits
/// for.
#[derive(Debug)]
pub struct BlobSync<S> {
    next_revision: u64,
    next_request: u32,
    pending: Option<Publish<S>>,
    writes: HashMap<u32, Write>,
    requests: HashMap<Vec<u8>, u32>,
}

impl<S> Default for BlobSync<S> {
    fn default() -> Self {
        Self {
            next_revision: 0,
            next_request: 0,
            pending: None,
            writes: HashMap::new(),
            requests: HashMap::new(),
        }
    }
}

impl<S> BlobSync<S> {
    pub fn pending(&self) -> Option<&Publish<S>> {
        self.pending.as_ref()
    }

    pub fn waiting_writes(&self) -> usize {
        self.writes.len()
    }

    /// Takes a new checkpoint in place of any waiting one and says which of
    /// its blobs have to be written. A blob already confirmed, or already
    /// being written, is not written again. Writes that no checkpoint needs
    /// any more are forgotten.
    pub fn queue(
        &mut self,
        state: S,
        blob_ids: &[&[u8]],
        terminal: TerminalAction,
        mut confirmed: impl FnMut(&[u8]) -> bool,
    ) -> Queued {
        self.next_revision = self.next_revision.wrapping_add(1);
        if self.next_revision == 0 {
            self.next_revision = 1;
        }
        let revision = self.next_revision;
        let terminal = match self.pending.take() {
            Some(waiting) => TerminalAction::merged(waiting.terminal, terminal),
            None => terminal,
        };
        let mut required = HashSet::new();
        let mut writes = Vec::new();
        for (index, id) in blob_ids.iter().enumerate() {
            if id.is_empty() {
                continue;
            }
            required.insert(id.to_vec());
            if confirmed(id) || self.requests.contains_key(*id) {
                continue;
            }
            self.next_request = self.next_request.wrapping_add(1);
            if self.next_request == 0 {
                self.next_request = 1;
            }
            let request_id = self.next_request;
            self.writes.insert(request_id, Write { key: id.to_vec() });
            self.requests.insert(id.to_vec(), request_id);
            writes.push(BlobWrite { request_id, index });
        }
        let checkpointing = !terminal.is_none();
        self.pending = Some(Publish {
            revision,
            state,
            required,
            terminal,
        });
        let (writes_map, requests) = (&mut self.writes, &mut self.requests);
        let needed = &self.pending.as_ref().expect("just set").required;
        writes_map.retain(|_, write| {
            let keep = needed.contains(&write.key);
            if !keep {
                requests.remove(&write.key);
            }
            keep
        });
        Queued {
            writes,
            checkpointing,
        }
    }

    /// Takes in the client's answer to a blob write.
    pub fn answered(&mut self, request_id: u32, error: Option<&str>) -> Answer {
        let Some(write) = self.writes.remove(&request_id) else {
            return Answer::Unknown;
        };
        self.requests.remove(&write.key);
        let needed = self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.required.contains(&write.key));
        match error {
            None => Answer::Stored { key: write.key },
            Some(_) if !needed => Answer::Refused,
            Some(message) => Answer::Abandon {
                cause: format!(
                    "write checkpoint blob {}: {}",
                    hex(&write.key),
                    first_non_empty([message, "client blob store rejected write"])
                ),
            },
        }
    }

    /// The checkpoint, if every blob it names is confirmed; it is no longer
    /// waiting then.
    pub fn take_ready(&mut self, mut confirmed: impl FnMut(&[u8]) -> bool) -> Option<Publish<S>> {
        let pending = self.pending.as_ref()?;
        if !pending.required.iter().all(|key| confirmed(key)) {
            return None;
        }
        self.pending.take()
    }

    /// Gives up the waiting checkpoint and the writes. Returns it.
    pub fn abandon(&mut self) -> Option<Publish<S>> {
        self.writes.clear();
        self.requests.clear();
        self.pending.take()
    }

    /// The writes were not answered in time.
    pub fn timed_out(&self) -> Timeout {
        match self.writes.len() {
            0 => Timeout::Check,
            count => Timeout::Abandon {
                cause: format!("{count} checkpoint blob writes timed out"),
            },
        }
    }
}

/// A blob key as lowercase hexadecimal.
pub fn hex(key: &[u8]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}
