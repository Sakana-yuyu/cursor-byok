//! What a turn does next, against what Go's `reconcileStream` did to streams
//! it could do it to without calling a provider.

use cursor_backend::broker::{Phase, Status};
use cursor_backend::control::{
    Control, ORPHAN_SUBSCRIBER_GRACE_PERIOD, ProviderAction, Snapshot, Step, maybe_orphaned,
    provider_token_matches, should_stop,
};
use cursor_backend::pending::resumes_after_interaction;
use cursor_backend::turn::{Disposition, PendingCompletion};
use serde_json::Value;

fn status(name: &str) -> Status {
    match name {
        "created" => Status::Created,
        "streaming" => Status::Streaming,
        "completed" => Status::Completed,
        "canceled" => Status::Canceled,
        "failed" => Status::Failed,
        other => panic!("{other}"),
    }
}

fn phase(name: &str) -> Phase {
    match name {
        "" | "idle" => Phase::Idle,
        "provider_running" => Phase::ProviderRunning,
        "waiting_external" => Phase::WaitingExternal,
        "awaiting_user" => Phase::AwaitingUser,
        "compacting" => Phase::Compacting,
        "checkpointing" => Phase::Checkpointing,
        "completed" => Phase::Completed,
        "failed" => Phase::Failed,
        "canceled" => Phase::Canceled,
        other => panic!("{other}"),
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::ProviderRunning => "provider_running",
        Phase::WaitingExternal => "waiting_external",
        Phase::AwaitingUser => "awaiting_user",
        Phase::Compacting => "compacting",
        Phase::Checkpointing => "checkpointing",
        Phase::Completed => "completed",
        Phase::Failed => "failed",
        Phase::Canceled => "canceled",
    }
}

fn action(name: &str) -> ProviderAction {
    match name {
        "" => ProviderAction::None,
        "start" => ProviderAction::Start,
        "resume" => ProviderAction::Resume,
        other => panic!("{other}"),
    }
}

fn disposition(name: &str) -> Disposition {
    match name {
        "" => Disposition::None,
        "resume_after_external" => Disposition::ResumeAfterExternal,
        "complete_after_external" => Disposition::CompleteAfterExternal,
        other => panic!("{other}"),
    }
}

fn completion(disposition: Disposition) -> PendingCompletion {
    PendingCompletion {
        conversation_id: "c1".into(),
        request_id: "r1".into(),
        turn_seq: 3,
        model_call_id: "m".into(),
        provider_pass: 2,
        disposition,
        ..PendingCompletion::default()
    }
}

#[test]
fn what_the_turn_does_next_matches_go() {
    let golden = include_str!("golden/control.jsonl");
    let (mut reconciled, mut requested, mut unrun) = (0, 0, 0);
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let st = status(row["status"].as_str().unwrap());
        let mut phase_now = phase(row["phase"].as_str().unwrap());
        let token = row["token"].as_u64().unwrap();
        assert_eq!(
            provider_token_matches(token, row["checkToken"].as_u64().unwrap()),
            row["tokenMatches"].as_bool().unwrap(),
            "{line}"
        );
        assert_eq!(
            should_stop(st, phase_now),
            row["stops"].as_bool().unwrap(),
            "{line}"
        );
        let subscribers = usize::try_from(row["subscribers"].as_u64().unwrap()).unwrap();
        // The watchdog is only looked at when it could be scheduled at all.
        let _ = maybe_orphaned(subscribers, st);

        let kinds: Vec<&str> = row["interactions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|kind| kind.as_str().unwrap())
            .collect();
        let completion_name = row["completion"].as_str().unwrap();
        let mut control = Control {
            action: action(row["action"].as_str().unwrap()),
            completion: row["hasCompletion"]
                .as_bool()
                .unwrap()
                .then(|| completion(disposition(completion_name))),
        };
        let snapshot = Snapshot {
            status: st,
            provider_active: row["active"].as_bool().unwrap(),
            pending_execs: usize::try_from(row["execs"].as_u64().unwrap()).unwrap(),
            pending_interactions: kinds.len(),
            awaiting_user: kinds.iter().any(|kind| !resumes_after_interaction(kind)),
            compaction_pending: row["compaction"].as_bool().unwrap(),
        };
        let mut timer = false;
        match row["op"].as_str().unwrap() {
            "reconcile" => {
                match control.reconcile(&snapshot) {
                    Step::Nothing => {}
                    Step::Phase(next) => {
                        phase_now = next;
                        timer = next == Phase::WaitingExternal;
                    }
                    other => panic!("{other:?} {line}"),
                }
                reconciled += 1;
            }
            "request" => {
                control.request(action(row["request"].as_str().unwrap()));
                // The provider is running, so nothing else happens.
                assert_eq!(control.reconcile(&snapshot), Step::Nothing);
                requested += 1;
            }
            "unrun" => {
                let step = control.reconcile(&snapshot);
                if row["heavy"].as_bool().unwrap() {
                    assert!(
                        matches!(step, Step::Complete(_) | Step::DriveProvider),
                        "{step:?} {line}"
                    );
                }
                unrun += 1;
                continue;
            }
            other => panic!("{other}"),
        }
        assert_eq!(
            phase_name(phase_now),
            if row["phaseAfter"] == "" {
                "idle"
            } else {
                row["phaseAfter"].as_str().unwrap()
            },
            "{line}"
        );
        assert_eq!(
            control.action.as_str(),
            row["actionAfter"].as_str().unwrap(),
            "{line}"
        );
        assert_eq!(
            control.completion.is_some(),
            row["completionAfter"].as_bool().unwrap(),
            "{line}"
        );
        assert_eq!(timer, row["timerAfter"].as_bool().unwrap(), "{line}");
    }
    assert_eq!(reconciled + requested + unrun, 700);
    assert!(reconciled > 100 && requested > 100 && unrun > 100);
}

#[test]
fn a_finished_pass_with_nothing_pending_is_either_resumed_or_completed() {
    let snapshot = Snapshot::default();
    // Resume: the provider is called again, and the completion is spent.
    let mut control = Control::default();
    control.remember_completion(completion(Disposition::ResumeAfterExternal));
    assert_eq!(control.reconcile(&snapshot), Step::DriveProvider);
    assert_eq!(control.completion, None);
    assert_eq!(control.action, ProviderAction::Resume);
    // A start that was asked for is not turned into a resume.
    let mut control = Control {
        action: ProviderAction::Start,
        completion: Some(completion(Disposition::ResumeAfterExternal)),
    };
    assert_eq!(control.reconcile(&snapshot), Step::DriveProvider);
    assert_eq!(control.action, ProviderAction::Start);
    // Complete: the turn is over, and the completion is handed on.
    let mut control = Control::default();
    control.remember_completion(completion(Disposition::None));
    let step = control.reconcile(&snapshot);
    let Step::Complete(done) = step else {
        panic!("{step:?}")
    };
    assert_eq!(done.disposition, Disposition::CompleteAfterExternal);
    assert_eq!(control, Control::default());
    // Nothing asked: idle.
    assert_eq!(
        Control::default().reconcile(&snapshot),
        Step::Phase(Phase::Idle)
    );
}

#[test]
fn a_pass_that_starts_has_what_was_asked_of_it_done() {
    let mut control = Control::default();
    control.request(ProviderAction::Resume);
    control.request(ProviderAction::Start);
    control.request(ProviderAction::Resume);
    assert_eq!(control.action, ProviderAction::Start);
    control.pass_started();
    assert_eq!(control.action, ProviderAction::None);
    control.request(ProviderAction::Resume);
    control.request(ProviderAction::None);
    assert_eq!(control.action, ProviderAction::None);
}

#[test]
fn completions_that_are_remembered_twice_are_merged() {
    let mut control = Control::default();
    control.remember_completion(PendingCompletion {
        model_call_id: "m1".into(),
        disposition: Disposition::ResumeAfterExternal,
        ..PendingCompletion::default()
    });
    control.remember_completion(PendingCompletion {
        provider_pass: 4,
        disposition: Disposition::CompleteAfterExternal,
        ..PendingCompletion::default()
    });
    let merged = control.completion.unwrap();
    assert_eq!(
        (
            merged.model_call_id.as_str(),
            merged.provider_pass,
            merged.disposition
        ),
        ("m1", 4, Disposition::CompleteAfterExternal)
    );
}

#[test]
fn a_stream_waiting_on_the_client_is_in_the_phase_that_says_on_what() {
    let waiting = Snapshot {
        pending_execs: 1,
        ..Snapshot::default()
    };
    let mut control = Control::default();
    assert_eq!(
        control.reconcile(&waiting),
        Step::Phase(Phase::WaitingExternal)
    );
    let compacting = Snapshot {
        compaction_pending: true,
        ..waiting
    };
    assert_eq!(
        control.reconcile(&compacting),
        Step::Phase(Phase::Compacting)
    );
    let asking = Snapshot {
        awaiting_user: true,
        ..compacting
    };
    assert_eq!(control.reconcile(&asking), Step::Phase(Phase::AwaitingUser));
    let only_compacting = Snapshot {
        compaction_pending: true,
        ..Snapshot::default()
    };
    assert_eq!(
        control.reconcile(&only_compacting),
        Step::Phase(Phase::Compacting)
    );
    // Only a question counts as waiting for the user, not an exec.
    let user_only = Snapshot {
        awaiting_user: true,
        ..Snapshot::default()
    };
    assert_eq!(control.reconcile(&user_only), Step::Phase(Phase::Idle));
}

#[test]
fn a_stream_that_is_over_or_running_is_left_be() {
    let busy = Snapshot {
        provider_active: true,
        pending_execs: 1,
        ..Snapshot::default()
    };
    let mut control = Control {
        action: ProviderAction::Start,
        completion: Some(completion(Disposition::None)),
    };
    assert_eq!(control.reconcile(&busy), Step::Nothing);
    let over = Snapshot {
        status: Status::Canceled,
        ..Snapshot::default()
    };
    assert_eq!(control.reconcile(&over), Step::Nothing);
    assert_eq!(control.action, ProviderAction::Start);
    assert!(control.completion.is_some());
}

#[test]
fn tokens_and_orphans() {
    assert!(provider_token_matches(3, 3));
    assert!(!provider_token_matches(3, 2));
    assert!(!provider_token_matches(0, 0));
    assert!(should_stop(Status::Failed, Phase::Idle));
    assert!(should_stop(Status::Streaming, Phase::Canceled));
    assert!(!should_stop(Status::Streaming, Phase::Checkpointing));
    assert!(maybe_orphaned(0, Status::Streaming));
    assert!(!maybe_orphaned(1, Status::Streaming));
    assert!(!maybe_orphaned(0, Status::Completed));
    assert_eq!(ORPHAN_SUBSCRIBER_GRACE_PERIOD.as_secs(), 180);
}
