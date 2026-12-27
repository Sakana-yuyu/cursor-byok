use cursor_backend::done::{DoneAttempt, DoneFacts, done_plan};
use cursor_backend::done_driver::*;
use cursor_backend::turn::{Disposition, PendingCompletion};

#[derive(Default)]
struct Rec {
    log: Vec<&'static str>,
    empty_stop: bool,
    recover: bool,
    cont: bool,
    fail_at: Option<&'static str>,
}

impl Rec {
    fn note(&mut self, name: &'static str) -> Result<(), String> {
        self.log.push(name);
        if self.fail_at == Some(name) {
            Err(name.into())
        } else {
            Ok(())
        }
    }
}

impl Effects for Rec {
    fn subagent_empty_stop(&mut self, _: &PendingCompletion) -> Result<bool, String> {
        self.note("empty_stop")?;
        Ok(self.empty_stop)
    }
    fn recover_empty_truncation(&mut self, _: &PendingCompletion) -> Result<bool, String> {
        self.note("recover")?;
        Ok(self.recover)
    }
    fn continue_output(&mut self, _: &PendingCompletion) -> Result<bool, String> {
        self.note("continue")?;
        Ok(self.cont)
    }
    fn publish_checkpoint(&mut self) -> Result<(), String> {
        self.note("checkpoint")
    }
    fn request_resume(&mut self) -> Result<(), String> {
        self.note("resume")
    }
    fn complete_turn(&mut self, _: &PendingCompletion) -> Result<(), String> {
        self.note("complete")
    }
    fn fail_truncated(&mut self, _: &PendingCompletion) -> Result<(), String> {
        self.note("fail_truncated")
    }
}

fn plan_for(finish: &str, had_tool: bool, text: &str) -> Vec<DoneAttempt> {
    done_plan(&DoneFacts {
        finish_reason: finish,
        had_tool,
        text,
        ..DoneFacts::default()
    })
}

fn run(rec: &mut Rec, plan: &[DoneAttempt]) -> Result<Handled, String> {
    carry_out(rec, plan, &PendingCompletion::default())
}

#[test]
fn plain_reply_completes_after_the_subagent_check() {
    let mut rec = Rec::default();
    assert_eq!(
        run(&mut rec, &plan_for("stop", false, "hi")),
        Ok(Handled::Completed)
    );
    assert_eq!(rec.log, ["empty_stop", "complete"]);
    let mut rec = Rec {
        empty_stop: true,
        ..Rec::default()
    };
    assert_eq!(
        run(&mut rec, &plan_for("stop", false, "")),
        Ok(Handled::SubagentEmptyStop)
    );
    assert_eq!(rec.log, ["empty_stop"]);
}

#[test]
fn tools_resume_the_provider() {
    let mut rec = Rec::default();
    assert_eq!(
        run(&mut rec, &plan_for("tool_use", true, "")),
        Ok(Handled::Resumed)
    );
    assert_eq!(rec.log, ["empty_stop", "checkpoint", "resume"]);
}

#[test]
fn truncation_paths() {
    let mut rec = Rec {
        recover: true,
        ..Rec::default()
    };
    assert_eq!(
        run(&mut rec, &plan_for("length", false, "")),
        Ok(Handled::RecoveredTruncation)
    );
    assert_eq!(rec.log, ["empty_stop", "recover"]);
    // Nothing to recover with: the turn completes.
    let mut rec = Rec::default();
    assert_eq!(
        run(&mut rec, &plan_for("length", false, "")),
        Ok(Handled::Completed)
    );
    assert_eq!(rec.log, ["empty_stop", "recover", "complete"]);
    let mut rec = Rec {
        cont: true,
        ..Rec::default()
    };
    assert_eq!(
        run(&mut rec, &plan_for("length", false, "partial")),
        Ok(Handled::ContinuedOutput)
    );
    let mut rec = Rec::default();
    assert_eq!(
        run(&mut rec, &plan_for("length", false, "partial")),
        Ok(Handled::FailedTruncated)
    );
    assert_eq!(rec.log, ["empty_stop", "continue", "fail_truncated"]);
}

#[test]
fn existing_completions_and_waits() {
    let mut rec = Rec::default();
    let resume = [DoneAttempt::ExistingCompletion {
        disposition: Disposition::ResumeAfterExternal,
    }];
    assert_eq!(run(&mut rec, &resume), Ok(Handled::Resumed));
    assert_eq!(rec.log, ["checkpoint", "resume"]);
    let mut rec = Rec::default();
    let complete = [DoneAttempt::ExistingCompletion {
        disposition: Disposition::CompleteAfterExternal,
    }];
    assert_eq!(run(&mut rec, &complete), Ok(Handled::Completed));
    assert_eq!(rec.log, ["complete"]);
    let wait = [DoneAttempt::WaitForClient {
        awaiting_user: false,
        disposition: Disposition::None,
    }];
    assert_eq!(run(&mut Rec::default(), &wait), Ok(Handled::Nothing));
    assert_eq!(run(&mut Rec::default(), &[]), Ok(Handled::Nothing));
}

#[test]
fn an_error_ends_the_walk() {
    let mut rec = Rec {
        fail_at: Some("checkpoint"),
        ..Rec::default()
    };
    assert_eq!(
        run(&mut rec, &plan_for("tool_use", true, "")),
        Err("checkpoint".into())
    );
    assert_eq!(rec.log, ["empty_stop", "checkpoint"]);
}

mod errors {
    use cursor_backend::done::{ErrorAttempt, ErrorFacts, Provider400, error_plan};
    use cursor_backend::done_driver::*;

    #[derive(Default)]
    struct Rec {
        log: Vec<String>,
        narrow: Option<Result<bool, String>>,
        compact: Option<Result<bool, String>>,
        lower: Option<Result<bool, String>>,
        claim: bool,
        retry: Option<Result<bool, String>>,
        flush_fails: bool,
    }

    impl ErrorEffects for Rec {
        fn fail_if_non_terminal(&mut self, code: &str, cause: &str) -> Result<(), String> {
            self.log.push(format!("fail_nt:{code}:{cause}"));
            Ok(())
        }
        fn fail_stream(&mut self, code: &str, cause: &str) -> Result<(), String> {
            self.log.push(format!("fail:{code}:{cause}"));
            Ok(())
        }
        fn flush_partial_output(&mut self) -> Result<(), String> {
            self.log.push("flush".into());
            if self.flush_fails {
                Err("flush failed".into())
            } else {
                Ok(())
            }
        }
        fn narrow_budget(&mut self) -> Result<bool, String> {
            self.log.push("narrow".into());
            self.narrow.clone().unwrap_or(Ok(false))
        }
        fn compact_overflow(&mut self) -> Result<bool, String> {
            self.log.push("compact".into());
            self.compact.clone().unwrap_or(Ok(false))
        }
        fn lower_max_tokens(&mut self) -> Result<bool, String> {
            self.log.push("lower".into());
            self.lower.clone().unwrap_or(Ok(false))
        }
        fn claim_400(&mut self, _: Provider400) -> bool {
            self.log.push("claim".into());
            self.claim
        }
        fn request_resume(&mut self) -> Result<(), String> {
            self.log.push("resume".into());
            Ok(())
        }
        fn retry_stream(&mut self) -> Result<bool, String> {
            self.log.push("retry_stream".into());
            self.retry.clone().unwrap_or(Ok(false))
        }
        fn close_with_provider_error(&mut self, end_turn: bool) -> Result<(), String> {
            self.log.push(format!("close:{end_turn}"));
            Ok(())
        }
    }

    fn plan(f: ErrorFacts<'_>) -> Vec<ErrorAttempt> {
        error_plan(&f)
    }

    #[test]
    fn unrecovered_error_fails_unknown_after_saving_output() {
        let mut rec = Rec::default();
        let p = plan(ErrorFacts {
            provider_pass: 1,
            ..ErrorFacts::default()
        });
        assert_eq!(
            carry_out_error(&mut rec, &p, "boom"),
            Ok(ErrorHandled::FailedUnknown)
        );
        assert_eq!(
            rec.log,
            ["narrow", "retry_stream", "flush", "fail:unknown:boom"]
        );
    }

    #[test]
    fn ignored_and_budget_invalid() {
        let mut rec = Rec::default();
        let p = plan(ErrorFacts {
            interrupted_or_over: true,
            ..ErrorFacts::default()
        });
        assert_eq!(
            carry_out_error(&mut rec, &p, "x"),
            Ok(ErrorHandled::Ignored)
        );
        assert!(rec.log.is_empty());
        let p = plan(ErrorFacts {
            budget_invalid: true,
            ..ErrorFacts::default()
        });
        assert_eq!(
            carry_out_error(&mut rec, &p, "bad"),
            Ok(ErrorHandled::FailedBudgetInvalid)
        );
        assert_eq!(rec.log, ["fail_nt:context_budget_invalid:bad"]);
    }

    #[test]
    fn recoveries_in_order() {
        let facts = ErrorFacts {
            context_length_exceeded: true,
            max_tokens_exceeded: true,
            provider_pass: 1,
            ..ErrorFacts::default()
        };
        let mut rec = Rec {
            compact: Some(Ok(true)),
            ..Rec::default()
        };
        assert_eq!(
            carry_out_error(&mut rec, &plan(facts), "e"),
            Ok(ErrorHandled::Recovered)
        );
        assert_eq!(rec.log, ["narrow", "compact"]);
        let mut rec = Rec {
            narrow: Some(Ok(true)),
            ..Rec::default()
        };
        carry_out_error(&mut rec, &plan(facts), "e").unwrap();
        assert_eq!(rec.log, ["narrow"]);
        let mut rec = Rec {
            lower: Some(Ok(true)),
            ..Rec::default()
        };
        carry_out_error(&mut rec, &plan(facts), "e").unwrap();
        assert_eq!(rec.log, ["narrow", "compact", "lower"]);
    }

    #[test]
    fn recovery_errors_fail_the_stream() {
        let facts = ErrorFacts {
            context_length_exceeded: true,
            provider_pass: 1,
            ..ErrorFacts::default()
        };
        let mut rec = Rec {
            narrow: Some(Err("n".into())),
            ..Rec::default()
        };
        assert_eq!(
            carry_out_error(&mut rec, &plan(facts), "e"),
            Ok(ErrorHandled::FailedByRecoveryError)
        );
        assert_eq!(
            rec.log,
            ["narrow", "fail_nt:context_overflow_after_compaction:n"]
        );
        let mut rec = Rec {
            compact: Some(Err("c".into())),
            ..Rec::default()
        };
        carry_out_error(&mut rec, &plan(facts), "e").unwrap();
        assert_eq!(rec.log, ["narrow", "compact", "flush", "fail_nt:unknown:c"]);
        let mut rec = Rec {
            compact: Some(Err("c".into())),
            flush_fails: true,
            ..Rec::default()
        };
        carry_out_error(&mut rec, &plan(facts), "e").unwrap();
        assert_eq!(
            rec.log,
            ["narrow", "compact", "flush", "fail_nt:unknown:flush failed"]
        );
        let mut rec = Rec {
            retry: Some(Err("r".into())),
            ..Rec::default()
        };
        carry_out_error(&mut rec, &plan(ErrorFacts::default()), "e").unwrap();
        assert_eq!(rec.log, ["narrow", "retry_stream", "fail_nt:unknown:r"]);
    }

    #[test]
    fn a_400_gets_one_try_and_provider_errors_close_the_turn() {
        let facts = ErrorFacts {
            provider400: Some(Provider400::ContentExists),
            provider_pass: 1,
            ..ErrorFacts::default()
        };
        let mut rec = Rec {
            claim: true,
            ..Rec::default()
        };
        assert_eq!(
            carry_out_error(&mut rec, &plan(facts), "e"),
            Ok(ErrorHandled::Retried)
        );
        assert_eq!(rec.log, ["narrow", "claim", "resume"]);
        let mut rec = Rec::default();
        carry_out_error(&mut rec, &plan(facts), "e").unwrap();
        assert_eq!(rec.log.last().unwrap(), "fail:unknown:e");
        let facts = ErrorFacts {
            provider_terminal: true,
            had_tool: true,
            ..ErrorFacts::default()
        };
        let mut rec = Rec {
            retry: Some(Ok(false)),
            ..Rec::default()
        };
        assert_eq!(
            carry_out_error(&mut rec, &plan(facts), "e"),
            Ok(ErrorHandled::ClosedWithProviderError)
        );
        assert_eq!(rec.log, ["retry_stream", "close:false"]);
    }
}
