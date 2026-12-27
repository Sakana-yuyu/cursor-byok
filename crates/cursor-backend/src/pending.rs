//! The instructions and questions a turn has sent the client and not had
//! answered, and the memory of those it just had (the `Pending…` and
//! `RecentCompleted…` fields of Go's `ActiveStream`).

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// How long the answer to a call that was just completed is still known as
/// one that was, so a late message about it is not taken for a mistake.
pub const COMPLETED_RETENTION: Duration = Duration::from_secs(15);

/// What was completed lately, and when.
#[derive(Clone, Debug)]
pub struct Recent<K> {
    at: HashMap<K, Instant>,
}

impl<K> Default for Recent<K> {
    fn default() -> Self {
        Self { at: HashMap::new() }
    }
}

impl<K: Eq + Hash> Recent<K> {
    /// Forgets what was completed before the retention ran out.
    fn forget_old(&mut self, now: Instant) {
        if let Some(cutoff) = now.checked_sub(COMPLETED_RETENTION) {
            self.at.retain(|_, completed| *completed >= cutoff);
        }
    }

    /// Notes that `key` was completed now; what is old by now is forgotten.
    pub fn mark(&mut self, key: Option<K>, now: Instant) {
        self.forget_old(now);
        if let Some(key) = key {
            self.at.insert(key, now);
        }
    }

    /// Whether `key` was completed within the retention. What is old by now
    /// is forgotten.
    pub fn contains(&mut self, key: &K, now: Instant) -> bool {
        self.forget_old(now);
        self.at.contains_key(key)
    }

    /// What is remembered, as it is kept: old entries stay until the next
    /// time something is looked up or marked.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.at.keys()
    }

    /// Notes that `key` was completed at `at`, without forgetting anything.
    pub fn insert_at(&mut self, key: K, at: Instant) {
        self.at.insert(key, at);
    }
}

/// What to make of the result of an exec that is no longer, or not quite,
/// what was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staleness {
    /// The exec is not pending any more: its result is ignored.
    Gone,
    /// Pending still, though from an earlier pass: accepted, and worth saying so.
    Late,
    /// Pending, from this pass, or nothing to tell by.
    Current,
}

/// The execs and questions waiting for the client.
///
/// `E` and `I` are what is kept of each: the call and what is needed to
/// complete it.
#[derive(Debug)]
pub struct Bridges<E, I> {
    pub execs: HashMap<String, E>,
    pub interactions: HashMap<String, I>,
    pub recent_execs: Recent<u32>,
    pub recent_interactions: Recent<String>,
    /// Told when an exec is completed, to wake whoever waits for it.
    signals: HashMap<String, watch::Sender<bool>>,
}

impl<E, I> Default for Bridges<E, I> {
    fn default() -> Self {
        Self {
            execs: HashMap::new(),
            interactions: HashMap::new(),
            recent_execs: Recent::default(),
            recent_interactions: Recent::default(),
            signals: HashMap::new(),
        }
    }
}

impl<E, I> Bridges<E, I> {
    /// How many are waiting for the client.
    pub fn count(&self) -> usize {
        self.execs.len() + self.interactions.len()
    }

    /// A new turn: nothing is pending or remembered.
    pub fn begin_turn(&mut self) {
        self.execs.clear();
        self.interactions.clear();
        self.recent_execs = Recent::default();
        self.recent_interactions = Recent::default();
    }

    /// A signal that ends when the exec is completed. A second ask for an exec
    /// that has one gets `None`: it is waited for already.
    pub fn watch_completion(&mut self, exec_id: &str) -> Option<watch::Receiver<bool>> {
        if self.signals.contains_key(exec_id) {
            return None;
        }
        let (sender, receiver) = watch::channel(false);
        self.signals.insert(exec_id.to_owned(), sender);
        Some(receiver)
    }

    /// Whether somebody waits for the exec to be completed.
    pub fn is_watched(&self, exec_id: &str) -> bool {
        self.signals.contains_key(exec_id)
    }

    fn signal_completion(&mut self, exec_id: &str) {
        if let Some(signal) = self.signals.remove(exec_id) {
            signal.send_replace(true);
        }
    }

    /// An exec is completed: it is no longer pending, whoever waits for it is
    /// told, and its message is remembered for a while unless it has none.
    pub fn exec_completed(&mut self, exec_id: &str, message_id: u32, now: Instant) {
        self.execs.remove(exec_id);
        self.signal_completion(exec_id);
        if message_id != 0 {
            self.recent_execs.mark(Some(message_id), now);
        }
    }

    /// Whether the message of an exec was completed lately.
    pub fn recently_completed_exec(&mut self, message_id: u32, now: Instant) -> bool {
        message_id != 0 && self.recent_execs.contains(&message_id, now)
    }

    /// A question is completed: it is no longer pending, and is remembered for
    /// a while unless it has no name.
    pub fn interaction_completed(&mut self, interaction_id: &str, now: Instant) {
        self.interactions.remove(interaction_id);
        let key = (!interaction_id.trim().is_empty()).then(|| interaction_id.to_owned());
        self.recent_interactions.mark(key, now);
    }

    /// Whether a question was completed lately.
    pub fn recently_completed_interaction(&mut self, interaction_id: &str, now: Instant) -> bool {
        !interaction_id.trim().is_empty()
            && self
                .recent_interactions
                .contains(&interaction_id.to_owned(), now)
    }

    /// Takes all the pending execs away, for the stream is over. Whoever waits
    /// for one is told.
    pub fn take_execs(&mut self) -> Vec<E> {
        let taken: Vec<(String, E)> = self.execs.drain().collect();
        let mut execs = Vec::with_capacity(taken.len());
        for (exec_id, exec) in taken {
            self.signal_completion(&exec_id);
            execs.push(exec);
        }
        execs
    }

    /// What to make of an exec's result. Only an exec that is not pending any
    /// more is stale; one from an earlier pass that is still pending is
    /// accepted, for the pass only describes it.
    pub fn exec_staleness(&self, exec_id: &str, exec_pass: i32, current_pass: i32) -> Staleness {
        if exec_id.trim().is_empty() {
            return Staleness::Current;
        }
        if !self.execs.contains_key(exec_id) {
            return Staleness::Gone;
        }
        if current_pass <= 0 || exec_pass <= 0 || current_pass == exec_pass {
            Staleness::Current
        } else {
            Staleness::Late
        }
    }

    /// A question answered for an earlier pass is dropped, and counted as
    /// completed, so that what follows is not taken for a mistake. Whether it
    /// was.
    pub fn drop_stale_interaction(
        &mut self,
        interaction_id: &str,
        interaction_pass: i32,
        current_pass: i32,
        now: Instant,
    ) -> bool {
        if interaction_pass <= 0 || current_pass <= 0 || current_pass == interaction_pass {
            return false;
        }
        self.interaction_completed(interaction_id, now);
        true
    }
}

/// The tool a kind of question stands for; empty for none.
pub fn tool_for_interaction(kind: &str) -> &'static str {
    match kind.trim() {
        "ask_question" => "AskQuestion",
        "create_plan" => "CreatePlan",
        "web_search" => "WebSearch",
        "web_fetch" => "WebFetch",
        "switch_mode" => "SwitchMode",
        "pr_management" => "PrManagement",
        _ => "",
    }
}

/// Whether a tool is run by asking the client a question.
pub fn is_interaction_tool(name: &str) -> bool {
    matches!(
        name.trim(),
        "AskQuestion"
            | "CreatePlan"
            | "WebSearch"
            | "WebFetch"
            | "SwitchMode"
            | "CreatePr"
            | "UpdatePr"
    )
}

/// Whether the turn goes on by itself once the question is answered: all but
/// a plan do, which waits for the user to say.
pub fn resumes_after_interaction(kind: &str) -> bool {
    kind.trim() != "create_plan"
}
