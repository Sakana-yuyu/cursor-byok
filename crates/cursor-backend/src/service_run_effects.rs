//! The part of [`service_run::Effects`] that a stream's own actor can do
//! itself: saving the turn to the conversation file, opening the stream in the
//! broker and clearing what the last turn left on it. What belongs to other
//! parts (building the turn, the checkpoint, the provider) is either given in
//! beforehand or left as a request in [`RunRequest`].

use std::time::Instant;

use crate::broker::{Broker, Opening};
use crate::history::{ConversationFile, ConversationFileStore, HistoryEntry};
use crate::runtime::Runtime;
use crate::service_cancel::PendingExec;
use crate::service_run::{Effects, Persist, Prepared};
use cursor_proto::agent::v1::AgentMode;

/// What a run asks others to do, in the order it asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunRequest {
    ReplaceCheckpoint,
    PublishCheckpointForce,
    StartProvider,
    /// The checkpoint is published (not forced).
    PublishCheckpoint,
    /// The checkpoint-blob timer fired: the writes the client never
    /// confirmed are given up on (Go `handleCheckpointBlobTimeout`). The
    /// blob state is the driver's, so the actor only forwards the firing.
    CheckpointBlobsTimedOut,
}

/// What the run was told about the turn before it began.
pub struct TurnPlan {
    pub request_id: String,
    pub conversation_id: String,
    pub turn_seq: i64,
    pub model_id: String,
    pub model_name: String,
    pub mode: AgentMode,
    pub latest_user_text: String,
    pub prewarm: bool,
    /// A run of this request is going already.
    pub reuse_active: bool,
    pub persist: Persist,
    /// The conversation as bootstrapped; its metadata is kept on save.
    pub conversation: Option<ConversationFile>,
    pub entries: Vec<HistoryEntry>,
    /// A rewind keeps these entries of the old history in front of `entries`.
    pub rewind_prefix: Vec<HistoryEntry>,
    pub normalized_transcripts_folder: String,
    pub client_turn_count: Option<usize>,
}

/// A stream's side of a run.
pub struct StreamRun<'a> {
    pub store: &'a ConversationFileStore,
    pub broker: &'a Broker,
    pub runtime: &'a mut Runtime<PendingExec, crate::bridge::interaction::PendingInteraction>,
    pub plan: TurnPlan,
    pub requests: Vec<RunRequest>,
    /// What was saved: the conversation as the store has it.
    pub saved: Option<ConversationFile>,
}

impl Effects for StreamRun<'_> {
    fn prepare_stream_for_forced_turn(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn should_reuse_active_run(&mut self) -> bool {
        self.plan.reuse_active
    }

    fn prepare_turn(&mut self) -> Result<Prepared, String> {
        Ok(Prepared {
            persist: self.plan.persist,
        })
    }

    fn persist(&mut self, how: Persist) -> Result<(), String> {
        let entries = std::mem::take(&mut self.plan.entries);
        match how {
            Persist::Save => {
                let saved = self
                    .store
                    .save_with_entries(
                        &self.plan.conversation_id,
                        self.plan.conversation.as_ref(),
                        entries,
                    )
                    .map_err(|error| error.to_string())?;
                self.saved = Some(saved);
                Ok(())
            }
            Persist::Memory => {
                let mut conversation = self.plan.conversation.take().unwrap_or_default();
                conversation.append(entries);
                conversation.derive_loop_state();
                self.saved = Some(conversation);
                Ok(())
            }
            Persist::Rewind => {
                let source = self.plan.conversation.take();
                let (prefix, folder, client_turns) = (
                    std::mem::take(&mut self.plan.rewind_prefix),
                    std::mem::take(&mut self.plan.normalized_transcripts_folder),
                    self.plan.client_turn_count,
                );
                let (request_id, turn_seq) = (self.plan.request_id.clone(), self.plan.turn_seq);
                let mut replacement = prefix;
                replacement.extend(entries);
                let saved = self
                    .store
                    .replace_entries(&self.plan.conversation_id, replacement, |item| {
                        crate::rewind::apply_metadata(
                            item,
                            source.as_ref(),
                            &folder,
                            &request_id,
                            turn_seq,
                            client_turns,
                        );
                        Ok(())
                    })
                    .map_err(|error| error.to_string())?;
                self.saved = Some(saved);
                Ok(())
            }
        }
    }

    fn open_stream(&mut self) -> Result<(), String> {
        let plan = &self.plan;
        self.broker
            .open(Opening {
                request_id: &plan.request_id,
                conversation_id: &plan.conversation_id,
                turn_seq: plan.turn_seq,
                model_id: &plan.model_id,
                model_name: &plan.model_name,
                mode: plan.mode,
                latest_user_text: &plan.latest_user_text,
            })
            .map_err(|error| error.to_string())
    }

    fn replace_checkpoint(&mut self) -> Result<(), String> {
        self.requests.push(RunRequest::ReplaceCheckpoint);
        Ok(())
    }

    fn reset_turn_state(&mut self) {
        self.runtime.begin_turn(Instant::now());
    }

    fn publish_checkpoint_force(&mut self) -> Result<(), String> {
        self.requests.push(RunRequest::PublishCheckpointForce);
        Ok(())
    }

    fn is_prewarm(&mut self) -> bool {
        self.plan.prewarm
    }

    fn request_provider_start(&mut self) -> Result<(), String> {
        self.requests.push(RunRequest::StartProvider);
        Ok(())
    }
}
