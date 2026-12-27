//! A client's run (or prewarm) of a turn, in the order Go does it
//! (`service_intent.go` `handleRunIntent`). What touches the world is behind
//! [`Effects`], so the order can be tested without it.

/// How the run's turn is persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persist {
    /// The conversation is rewound: the entries replace what follows the prefix.
    Rewind,
    /// The turn's entries are saved with the conversation.
    Save,
    /// There is no store: the entries are only kept in memory.
    Memory,
}

/// What preparing the turn decided.
#[derive(Clone, Copy, Debug)]
pub struct Prepared {
    pub persist: Persist,
}

/// What a run does to the world.
pub trait Effects {
    /// A new message that forces a turn first gets its stream ready.
    fn prepare_stream_for_forced_turn(&mut self) -> Result<(), String>;
    /// An active run of the same conversation, request, model and turn is
    /// asked for again (a reconnect resending it).
    fn should_reuse_active_run(&mut self) -> bool;
    /// Normalises the message, merges scanned skills and MCP servers into the
    /// request context, builds or loads the conversation and the turn's
    /// entries, decides on a rewind and adds the replay of delegated work
    /// finished in the background.
    fn prepare_turn(&mut self) -> Result<Prepared, String>;
    fn persist(&mut self, how: Persist) -> Result<(), String>;
    fn open_stream(&mut self) -> Result<(), String>;
    /// The checkpoint of the new conversation replaces the stream's.
    fn replace_checkpoint(&mut self) -> Result<(), String>;
    /// Clears what the old turn left on the stream and sets what this run asks.
    fn reset_turn_state(&mut self);
    fn publish_checkpoint_force(&mut self) -> Result<(), String>;
    fn is_prewarm(&mut self) -> bool;
    fn request_provider_start(&mut self) -> Result<(), String>;
}

/// What became of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The run was already there.
    Reused,
    /// The turn is set up; a prewarm goes no further.
    Prewarmed,
    /// The provider was asked to start.
    Started,
}

/// Go `handleRunIntent`.
pub fn handle_run(effects: &mut impl Effects) -> Result<Outcome, String> {
    effects.prepare_stream_for_forced_turn()?;
    if effects.should_reuse_active_run() {
        return Ok(Outcome::Reused);
    }
    let prepared = effects.prepare_turn()?;
    effects.persist(prepared.persist)?;
    effects.open_stream()?;
    effects.replace_checkpoint()?;
    effects.reset_turn_state();
    effects.publish_checkpoint_force()?;
    if effects.is_prewarm() {
        return Ok(Outcome::Prewarmed);
    }
    effects.request_provider_start()?;
    Ok(Outcome::Started)
}
