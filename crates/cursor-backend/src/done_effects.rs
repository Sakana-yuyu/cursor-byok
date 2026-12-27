//! The part of [`done_driver::Effects`] that needs the conversation's history:
//! the recovery notes a pass's end may add (Go `actor_recovery.go` and
//! `scheduleOutputLimitContinuation`). What belongs to other parts (the
//! summary carried forward, the checkpoint, the provider, completing the
//! turn) is left as a [`DoneOutbound`] in the order it was asked.

use serde_json::json;

use crate::cancel::metadata_entry;
use crate::done_driver::Effects;
use crate::entries::{prompt_context_entry, wrap_system_reminder};
use crate::history::{ConversationFileStore, HistoryEntry};
use crate::subagent_recovery::{
    self as recovery, Decision, TruncationRecovery, current_turn_has_prompt_context_source,
};
use crate::turn::PendingCompletion;

pub const PROVIDER_OUTPUT_CONTINUATION_LIMIT: u32 = 3;
pub const PROVIDER_CONTINUATION_SOURCE: &str = "provider_incomplete_continuation";

pub fn continuation_reminder_text() -> &'static str {
    "The previous provider pass reached its output limit. Continue exactly from the prior assistant output, avoid repeating content already emitted, and finish the current task."
}

/// What the pass's end asked others to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DoneOutbound {
    SyncSummary,
    PublishCheckpoint,
    RequestResume,
    /// The turn looked at again after the request: the provider is to be
    /// called now.
    DriveProvider,
    /// The next pass may not ask for fewer output tokens than this.
    RaiseOutputFloor(i64),
    CompleteTurn(PendingCompletion),
    FailTruncated(PendingCompletion),
}

/// What is known of the pass that ended.
pub struct PassEnd<'a> {
    pub store: &'a ConversationFileStore,
    pub conversation_id: &'a str,
    pub request_id: &'a str,
    pub turn_seq: i64,
    pub model_call_id: &'a str,
    pub finish_reason: &'a str,
    pub text: &'a str,
    /// The max_tokens the pass asked for.
    pub request_max_tokens: i64,
    /// How many continuations this stream made already.
    pub continuations: u32,
    pub outbound: Vec<DoneOutbound>,
    /// The stream is to fail with this code and cause (the turn's phase set
    /// to failed first).
    pub failure: Option<(String, String)>,
    /// What was appended to the history, in order.
    pub appended: Vec<HistoryEntry>,
}

impl PassEnd<'_> {
    fn entries(&self) -> Result<Vec<HistoryEntry>, String> {
        Ok(self
            .store
            .load(self.conversation_id)
            .map_err(|e| e.to_string())?
            .map(|c| c.entries)
            .unwrap_or_default())
    }

    fn append(&mut self, entries: Vec<HistoryEntry>) -> Result<(), String> {
        self.store
            .append(self.conversation_id, entries.clone())
            .map_err(|e| e.to_string())?;
        self.appended.extend(entries);
        Ok(())
    }

    /// The steps that follow a note: carry the summary on, publish, resume.
    fn resume_after_note(&mut self) {
        self.outbound.push(DoneOutbound::SyncSummary);
        self.outbound.push(DoneOutbound::PublishCheckpoint);
        self.outbound.push(DoneOutbound::RequestResume);
    }
}

impl Effects for PassEnd<'_> {
    fn subagent_empty_stop(&mut self, _completion: &PendingCompletion) -> Result<bool, String> {
        let conversation = self
            .store
            .load(self.conversation_id)
            .map_err(|e| e.to_string())?;
        let Some(conversation) = conversation else {
            return Ok(false);
        };
        match recovery::decide(
            self.finish_reason,
            self.text,
            &conversation.subagent_type_name,
            &conversation.entries,
            self.turn_seq,
            self.request_id,
        ) {
            Decision::NotApplicable => Ok(false),
            Decision::Fail => {
                self.failure = Some((
                    recovery::EMPTY_STOP_TERMINAL_CODE.to_owned(),
                    recovery::EMPTY_STOP_ERROR_TEXT.to_owned(),
                ));
                Ok(true)
            }
            Decision::Recover(entry) => {
                self.append(vec![*entry])?;
                self.resume_after_note();
                Ok(true)
            }
        }
    }

    fn recover_empty_truncation(
        &mut self,
        _completion: &PendingCompletion,
    ) -> Result<bool, String> {
        let conversation = self
            .store
            .load(self.conversation_id)
            .map_err(|e| e.to_string())?;
        let Some(conversation) = conversation else {
            return Ok(false);
        };
        match recovery::decide_max_output_tokens(
            &conversation.entries,
            self.turn_seq,
            self.request_id,
            self.request_max_tokens,
        ) {
            TruncationRecovery::NotApplicable => Ok(false),
            TruncationRecovery::Recover { entry, floor } => {
                self.append(vec![*entry])?;
                self.outbound.push(DoneOutbound::RaiseOutputFloor(floor));
                self.resume_after_note();
                Ok(true)
            }
        }
    }

    fn continue_output(&mut self, _completion: &PendingCompletion) -> Result<bool, String> {
        if self.continuations >= PROVIDER_OUTPUT_CONTINUATION_LIMIT {
            return Ok(false);
        }
        self.continuations += 1;
        let mut entries = vec![metadata_entry(
            self.turn_seq,
            self.request_id,
            "provider_continuation_scheduled",
            &json!({
                "model_call_id": self.model_call_id,
                "attempt": self.continuations,
                "limit": PROVIDER_OUTPUT_CONTINUATION_LIMIT,
                "finish_reason": self.finish_reason.trim(),
            }),
        )];
        let injected = current_turn_has_prompt_context_source(
            &self.entries().unwrap_or_default(),
            self.turn_seq,
            PROVIDER_CONTINUATION_SOURCE,
        );
        if !injected {
            entries.push(prompt_context_entry(
                self.turn_seq,
                self.request_id,
                PROVIDER_CONTINUATION_SOURCE,
                "user",
                &wrap_system_reminder(continuation_reminder_text()),
            ));
        }
        self.append(entries)?;
        self.resume_after_note();
        Ok(true)
    }

    fn publish_checkpoint(&mut self) -> Result<(), String> {
        self.outbound.push(DoneOutbound::PublishCheckpoint);
        Ok(())
    }

    fn request_resume(&mut self) -> Result<(), String> {
        self.outbound.push(DoneOutbound::RequestResume);
        Ok(())
    }

    fn complete_turn(&mut self, completion: &PendingCompletion) -> Result<(), String> {
        self.outbound
            .push(DoneOutbound::CompleteTurn(completion.clone()));
        Ok(())
    }

    fn fail_truncated(&mut self, completion: &PendingCompletion) -> Result<(), String> {
        self.outbound
            .push(DoneOutbound::FailTruncated(completion.clone()));
        Ok(())
    }
}
