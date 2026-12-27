//! One active run per conversation, the rest waiting in order (Go
//! `backend/forwarder/runqueue`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// What the queue needs to know about a run. Surrounding space is ignored.
pub trait Intent: Clone {
    fn conversation_id(&self) -> &str;
    fn request_id(&self) -> &str;
}

/// What became of a submitted run.
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// It owns the conversation and should start now.
    Start,
    /// It waits behind `owner`; `position` counts from 1.
    Queued { owner: String, position: usize },
    /// Nothing changed: the request is already there, lacks an id, or the queue
    /// is closed. `owner` is "" in the last two cases.
    Duplicate { owner: String },
}

/// A waiting run that was removed; `position` counts from 1.
#[derive(Debug)]
pub struct Cancellation<T> {
    pub intent: T,
    pub position: usize,
}

struct Conversation<T> {
    owner: String,
    owner_intent: T,
    pending: VecDeque<T>,
}

impl<T: Intent> Conversation<T> {
    fn position(&self, request_id: &str) -> Option<usize> {
        self.pending
            .iter()
            .position(|intent| intent.request_id().trim() == request_id)
    }

    fn remove(&mut self, request_id: &str) -> Option<Cancellation<T>> {
        let index = self.position(request_id)?;
        let intent = self.pending.remove(index)?;
        Some(Cancellation {
            intent,
            position: index + 1,
        })
    }
}

struct State<T> {
    conversations: HashMap<String, Conversation<T>>,
    closed: bool,
}

pub struct RunQueue<T> {
    state: Mutex<State<T>>,
}

impl<T: Intent> Default for RunQueue<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                conversations: HashMap::new(),
                closed: false,
            }),
        }
    }
}

impl<T: Intent> RunQueue<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn submit(&self, intent: &T) -> Admission {
        match self.submit_checked(intent, |_, _| Ok::<(), std::convert::Infallible>(())) {
            Ok(admission) => admission,
        }
    }

    /// Submits, letting `check` reject a repeated request id that does not match
    /// what was submitted first. `check(existing, incoming)` runs under the
    /// queue lock, so it must not call the queue.
    pub fn submit_checked<E>(
        &self,
        intent: &T,
        check: impl FnOnce(&T, &T) -> Result<(), E>,
    ) -> Result<Admission, E> {
        let conversation_id = intent.conversation_id().trim();
        let request_id = intent.request_id().trim();
        let ignored = Admission::Duplicate {
            owner: String::new(),
        };
        if conversation_id.is_empty() || request_id.is_empty() {
            return Ok(ignored);
        }
        let mut state = self.lock();
        if state.closed {
            return Ok(ignored);
        }
        let Some(conversation) = state.conversations.get_mut(conversation_id) else {
            state.conversations.insert(
                conversation_id.to_owned(),
                Conversation {
                    owner: request_id.to_owned(),
                    owner_intent: intent.clone(),
                    pending: VecDeque::new(),
                },
            );
            return Ok(Admission::Start);
        };
        let owner = conversation.owner.clone();
        let existing = if owner == request_id {
            Some(&conversation.owner_intent)
        } else {
            conversation
                .position(request_id)
                .map(|index| &conversation.pending[index])
        };
        if let Some(existing) = existing {
            check(existing, intent)?;
            return Ok(Admission::Duplicate { owner });
        }
        conversation.pending.push_back(intent.clone());
        Ok(Admission::Queued {
            owner,
            position: conversation.pending.len(),
        })
    }

    /// Ends the owner's turn and returns the run promoted in its place. Does
    /// nothing unless `request_id` owns the conversation.
    pub fn finish(&self, conversation_id: &str, request_id: &str) -> Option<T> {
        let conversation_id = conversation_id.trim();
        let request_id = request_id.trim();
        if request_id.is_empty() {
            return None;
        }
        let mut state = self.lock();
        let conversation = state.conversations.get_mut(conversation_id)?;
        if conversation.owner != request_id {
            return None;
        }
        let Some(next) = conversation.pending.pop_front() else {
            state.conversations.remove(conversation_id);
            return None;
        };
        conversation.owner = next.request_id().trim().to_owned();
        conversation.owner_intent = next.clone();
        Some(next)
    }

    /// Removes a waiting run from a known conversation.
    pub fn cancel_queued(
        &self,
        conversation_id: &str,
        request_id: &str,
    ) -> Option<Cancellation<T>> {
        let mut state = self.lock();
        state
            .conversations
            .get_mut(conversation_id.trim())?
            .remove(request_id.trim())
    }

    /// Removes a waiting run when only the request id is known. Does nothing if
    /// more than one waiting run has that id.
    pub fn cancel_queued_by_request_id(
        &self,
        request_id: &str,
    ) -> Option<(String, Cancellation<T>)> {
        let request_id = request_id.trim();
        let mut state = self.lock();
        let mut matches = state.conversations.iter().flat_map(|(id, conversation)| {
            conversation
                .pending
                .iter()
                .filter(|intent| intent.request_id().trim() == request_id)
                .map(move |_| id)
        });
        let only = matches.next()?.clone();
        if matches.next().is_some() {
            return None;
        }
        let canceled = state.conversations.get_mut(&only)?.remove(request_id)?;
        Some((only, canceled))
    }

    /// Drops every conversation and admits nothing from here on.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.conversations.clear();
    }

    pub fn is_owner(&self, conversation_id: &str, request_id: &str) -> bool {
        let request_id = request_id.trim();
        !request_id.is_empty() && self.owner(conversation_id) == request_id
    }

    /// The request that owns the conversation, or "".
    pub fn owner(&self, conversation_id: &str) -> String {
        self.lock()
            .conversations
            .get(conversation_id.trim())
            .map(|conversation| conversation.owner.clone())
            .unwrap_or_default()
    }

    /// How many runs wait behind the owner.
    pub fn pending(&self, conversation_id: &str) -> usize {
        self.lock()
            .conversations
            .get(conversation_id.trim())
            .map_or(0, |conversation| conversation.pending.len())
    }

    // Every change is complete before anything that can panic runs, so a
    // poisoned lock still holds consistent state.
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
