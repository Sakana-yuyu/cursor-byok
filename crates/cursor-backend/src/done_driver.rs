//! Carrying out the list `done_plan` gives for a pass that ended well (Go
//! `handleProviderDoneEvent`, after the pass's output is saved): each attempt
//! is tried in order and the first that applies ends it.

use crate::done::DoneAttempt;
use crate::turn::{Disposition, PendingCompletion};

/// What the attempts do to the world.
pub trait Effects {
    /// A subagent stopped with nothing to say after a tool's result: asks it
    /// to answer. Whether it did.
    fn subagent_empty_stop(&mut self, completion: &PendingCompletion) -> Result<bool, String>;
    /// The reply was cut with nothing to read: asks the model to answer.
    fn recover_empty_truncation(&mut self, completion: &PendingCompletion) -> Result<bool, String>;
    /// The reply was cut after some text: continues it. Whether it did (the
    /// number of continuations is limited).
    fn continue_output(&mut self, completion: &PendingCompletion) -> Result<bool, String>;
    fn publish_checkpoint(&mut self) -> Result<(), String>;
    /// Asks the provider for another pass.
    fn request_resume(&mut self) -> Result<(), String>;
    /// Completes the turn (history, usage, checkpoint with the completion).
    fn complete_turn(&mut self, completion: &PendingCompletion) -> Result<(), String>;
    /// Ends the turn as failed for the reply's truncation.
    fn fail_truncated(&mut self, completion: &PendingCompletion) -> Result<(), String>;
}

/// How the pass's end was dealt with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    SubagentEmptyStop,
    Resumed,
    RecoveredTruncation,
    ContinuedOutput,
    FailedTruncated,
    Completed,
    /// The plan held nothing that applied (a wait for the client is the
    /// stream actor's, not the driver's).
    Nothing,
}

/// Goes through the plan. An error ends it; the caller fails the stream.
pub fn carry_out(
    effects: &mut impl Effects,
    plan: &[DoneAttempt],
    completion: &PendingCompletion,
) -> Result<Handled, String> {
    for attempt in plan {
        match *attempt {
            DoneAttempt::WaitForClient { .. } => return Ok(Handled::Nothing),
            DoneAttempt::SubagentEmptyStop => {
                if effects.subagent_empty_stop(completion)? {
                    return Ok(Handled::SubagentEmptyStop);
                }
            }
            DoneAttempt::ExistingCompletion { disposition } => {
                if disposition == Disposition::ResumeAfterExternal {
                    effects.publish_checkpoint()?;
                    effects.request_resume()?;
                    return Ok(Handled::Resumed);
                }
                effects.complete_turn(completion)?;
                return Ok(Handled::Completed);
            }
            DoneAttempt::ResumeAfterTools => {
                effects.publish_checkpoint()?;
                effects.request_resume()?;
                return Ok(Handled::Resumed);
            }
            DoneAttempt::RecoverEmptyTruncation => {
                if effects.recover_empty_truncation(completion)? {
                    return Ok(Handled::RecoveredTruncation);
                }
            }
            DoneAttempt::ContinueOutput => {
                if effects.continue_output(completion)? {
                    return Ok(Handled::ContinuedOutput);
                }
            }
            DoneAttempt::FailTruncated => {
                effects.fail_truncated(completion)?;
                return Ok(Handled::FailedTruncated);
            }
            DoneAttempt::Complete => {
                effects.complete_turn(completion)?;
                return Ok(Handled::Completed);
            }
        }
    }
    Ok(Handled::Nothing)
}

use crate::done::{ErrorAttempt, Provider400};
use crate::turn_failure::COMPACTION_OVERFLOW_TERMINAL_CODE;

/// What the attempts at a pass that ended with an error do to the world.
pub trait ErrorEffects {
    /// Fails the stream unless it is over (Go `failStreamIfNonTerminal`).
    fn fail_if_non_terminal(&mut self, code: &str, cause: &str) -> Result<(), String>;
    /// Marks the turn failed and fails the stream (Go `setTurnPhase` +
    /// `failStream`).
    fn fail_stream(&mut self, code: &str, cause: &str) -> Result<(), String>;
    /// Writes the output the client has seen to the history first.
    fn flush_partial_output(&mut self) -> Result<(), String>;
    fn narrow_budget(&mut self) -> Result<bool, String>;
    fn compact_overflow(&mut self) -> Result<bool, String>;
    fn lower_max_tokens(&mut self) -> Result<bool, String>;
    /// Takes the one try a 400 of this kind gets. Whether it was free.
    fn claim_400(&mut self, reason: Provider400) -> bool;
    fn request_resume(&mut self) -> Result<(), String>;
    fn retry_stream(&mut self) -> Result<bool, String>;
    /// Marks the turn failed and ends it with the provider's error.
    fn close_with_provider_error(&mut self, end_turn: bool) -> Result<(), String>;
}

/// How the pass's error was dealt with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorHandled {
    Ignored,
    FailedBudgetInvalid,
    Recovered,
    Retried,
    ClosedWithProviderError,
    FailedUnknown,
    /// The error that came while dealing with it ended the stream instead.
    FailedByRecoveryError,
}

/// Goes through the plan for an error. `cause` is the error's text.
pub fn carry_out_error(
    effects: &mut impl ErrorEffects,
    plan: &[ErrorAttempt],
    cause: &str,
) -> Result<ErrorHandled, String> {
    // A failed attempt first saves what the client has seen, then fails the
    // stream with the attempt's error; a failure to save fails it instead.
    fn flush_and_fail(
        effects: &mut impl ErrorEffects,
        error: &str,
    ) -> Result<ErrorHandled, String> {
        if let Err(flush) = effects.flush_partial_output() {
            effects.fail_if_non_terminal("unknown", &flush)?;
            return Ok(ErrorHandled::FailedByRecoveryError);
        }
        effects.fail_if_non_terminal("unknown", error)?;
        Ok(ErrorHandled::FailedByRecoveryError)
    }
    for attempt in plan {
        match *attempt {
            ErrorAttempt::Ignore => return Ok(ErrorHandled::Ignored),
            ErrorAttempt::FailBudgetInvalid => {
                effects.fail_if_non_terminal("context_budget_invalid", cause)?;
                return Ok(ErrorHandled::FailedBudgetInvalid);
            }
            ErrorAttempt::NarrowBudget => match effects.narrow_budget() {
                Err(error) => {
                    effects.fail_if_non_terminal(COMPACTION_OVERFLOW_TERMINAL_CODE, &error)?;
                    return Ok(ErrorHandled::FailedByRecoveryError);
                }
                Ok(true) => return Ok(ErrorHandled::Recovered),
                Ok(false) => {}
            },
            ErrorAttempt::CompactOverflow => match effects.compact_overflow() {
                Err(error) => return flush_and_fail(effects, &error),
                Ok(true) => return Ok(ErrorHandled::Recovered),
                Ok(false) => {}
            },
            ErrorAttempt::LowerMaxTokens => match effects.lower_max_tokens() {
                Err(error) => return flush_and_fail(effects, &error),
                Ok(true) => return Ok(ErrorHandled::Recovered),
                Ok(false) => {}
            },
            ErrorAttempt::Retry400(reason) => {
                if effects.claim_400(reason) {
                    return match effects.request_resume() {
                        Ok(()) => Ok(ErrorHandled::Retried),
                        Err(error) => {
                            effects.fail_if_non_terminal("unknown", &error)?;
                            Ok(ErrorHandled::FailedByRecoveryError)
                        }
                    };
                }
            }
            ErrorAttempt::RetryStream => match effects.retry_stream() {
                Err(error) => {
                    effects.fail_if_non_terminal("unknown", &error)?;
                    return Ok(ErrorHandled::FailedByRecoveryError);
                }
                Ok(true) => return Ok(ErrorHandled::Retried),
                Ok(false) => {}
            },
            ErrorAttempt::CloseWithProviderError { end_turn } => {
                effects.close_with_provider_error(end_turn)?;
                return Ok(ErrorHandled::ClosedWithProviderError);
            }
            ErrorAttempt::FailUnknown => {
                if let Err(flush) = effects.flush_partial_output() {
                    effects.fail_if_non_terminal("unknown", &flush)?;
                    return Ok(ErrorHandled::FailedByRecoveryError);
                }
                effects.fail_stream("unknown", cause)?;
                return Ok(ErrorHandled::FailedUnknown);
            }
        }
    }
    Ok(ErrorHandled::Ignored)
}
