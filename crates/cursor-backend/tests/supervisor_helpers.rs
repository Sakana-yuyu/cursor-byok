use std::collections::BTreeMap;

use cursor_backend::loop_detector::Checkpoint;
use cursor_backend::supervisor_helpers::*;

fn cp() -> Checkpoint {
    Checkpoint {
        aggregate_id: String::new(),
        task_id: String::new(),
        round: 1,
        phase: String::new(),
        step: 0,
        recent_tool_names: vec![],
        changed_file_summaries: vec![],
        progress_summary: String::new(),
        blocker: String::new(),
        effective_progress_at: None,
        event_sequence: 0,
    }
}

#[test]
fn ready_for_review() {
    assert!(!checkpoint_ready_for_review(&cp()));
    let mut c = cp();
    c.recent_tool_names.push("Read".into());
    assert!(checkpoint_ready_for_review(&c));
    let mut c = cp();
    c.blocker = "  ".into();
    assert!(!checkpoint_ready_for_review(&c));
    c.blocker = " x ".into();
    assert!(checkpoint_ready_for_review(&c));
    for p in ["completed", "failed", "canceled"] {
        let mut c = cp();
        c.phase = p.into();
        assert!(checkpoint_ready_for_review(&c), "{p}");
    }
    let mut c = cp();
    c.phase = "running".into();
    assert!(!checkpoint_ready_for_review(&c));
}

#[test]
fn small_helpers() {
    assert_eq!(decision_guidance(" a ", "b"), "a");
    assert_eq!(decision_guidance(" ", " b "), "b");
    let mut m = BTreeMap::new();
    assert_eq!(allowed_tool_names(&m), None);
    m.insert("Write".to_string(), true);
    m.insert(" Read ".to_string(), true);
    m.insert("Off".to_string(), false);
    m.insert(" ".to_string(), true);
    assert_eq!(
        allowed_tool_names(&m),
        Some(vec!["Read".into(), "Write".into()])
    );
    assert_eq!(issue_code_or_default(None, "f"), "f");
    assert_eq!(issue_code_or_default(Some(" "), "f"), "f");
    assert_eq!(issue_code_or_default(Some("x"), "f"), "x");
    assert_eq!(issue_summary(None), "");
    assert_eq!(issue_summary(Some(" s ")), "s");
    assert_eq!(stale_event_reason(" p ", " d "), "p: d");
    assert_eq!(stale_event_reason("", " d "), "d");
    assert_eq!(stale_event_reason("p", " "), "p");
    assert_eq!(resolve_supervisor_model_id(" ", " b "), "b");
    assert_eq!(resolve_supervisor_model_id(" s ", "b"), "s");
    assert_eq!(supervision_status_from_task_status("timed_out"), "failed");
    assert_eq!(supervision_status_from_task_status("failed"), "failed");
    assert_eq!(supervision_status_from_task_status("canceled"), "canceled");
    assert_eq!(supervision_status_from_task_status("running"), "running");
    assert_eq!(supervision_status_from_task_status("pending"), "completed");
}

#[test]
fn worker_contract() {
    use std::time::Duration;
    let mut perms = BTreeMap::new();
    perms.insert("Write".to_string(), true);
    perms.insert(" Read ".to_string(), true);
    perms.insert("Shell".to_string(), false);
    let w = Worker {
        id: " t1 ".into(),
        description: " fix it ".into(),
        prompt: " do the thing ".into(),
        subagent_type: " ".into(),
        workspace_hint: " /ws ".into(),
        tool_permission: perms.clone(),
        timeout: Duration::from_secs(9),
    };
    let c = build_worker_contract(
        " a1 ",
        &w,
        Limits {
            max_corrections: 1,
            max_retries: 2,
            max_rounds: 3,
        },
    );
    assert_eq!(
        (c.aggregate_id.as_str(), c.task_id.as_str(), c.round),
        ("a1", "t1", 1)
    );
    assert_eq!(c.goal, "fix it");
    assert_eq!(c.expected_output, "fix it");
    assert_eq!(c.role, "generalPurpose");
    assert_eq!(c.allowed_tools, ["Read", "Write"]);
    assert_eq!(c.done_criteria, ["fix it", "do the thing"]);
    assert_eq!(
        (c.scope.as_str(), c.workspace_hint.as_str()),
        ("/ws", "/ws")
    );
    assert_eq!((c.max_corrections, c.max_retries, c.max_rounds), (1, 2, 3));
    assert_eq!(c.checkpoint_interval, Duration::from_millis(1500));
    assert_eq!(c.timeout, Duration::from_secs(9));
    assert_eq!(c.failure_policy, "isolate_failure");
    let w = Worker {
        description: " ".into(),
        prompt: "p".repeat(3000),
        ..w
    };
    let c = build_worker_contract("a", &w, Limits::default());
    assert!(c.goal.len() <= 2048 && c.goal.contains("[truncated: Supervisor goal"));
    assert_eq!(c.expected_output, "Return a concise worker result.");
    assert_eq!(c.done_criteria.len(), 1);
    assert!(c.done_criteria[0].len() <= 1024);
}

#[test]
fn review_checkpoint_and_progress() {
    let mut inner = cp();
    inner.progress_summary = " inner ".into();
    inner.round = 0;
    let snap = Snapshot {
        checkpoint: Some(inner),
        ..Snapshot::default()
    };
    assert_eq!(resolve_review_checkpoint(4, &snap).round, 4);
    assert_eq!(current_progress_summary(&snap), "inner");
    let snap = Snapshot {
        progress_summary: " own ".into(),
        ..snap
    };
    assert_eq!(current_progress_summary(&snap), "own");
    let snap = Snapshot {
        checkpoint: None,
        supervision_status: "failed".into(),
        error: " boom ".into(),
        ..Snapshot::default()
    };
    let c = resolve_review_checkpoint(2, &snap);
    assert_eq!(
        (c.round, c.phase.as_str(), c.blocker.as_str()),
        (2, "failed", "boom")
    );
    assert_eq!(current_progress_summary(&snap), "");
    let mut kept = cp();
    kept.round = 9;
    let snap = Snapshot {
        checkpoint: Some(kept),
        ..Snapshot::default()
    };
    assert_eq!(resolve_review_checkpoint(2, &snap).round, 9);
}

#[test]
fn actions() {
    let t = TaskProgress {
        round: 1,
        retries: 0,
        corrections: 0,
        escalation_used: false,
        max_rounds: 3,
        max_retries: 1,
        max_corrections: 1,
    };
    let f = ActionFacts {
        allow_reassign: true,
        reassign_model_available: true,
        allow_escalate: true,
        escalate_model_available: true,
        task_terminal: false,
        task_completed: false,
    };
    assert_eq!(allowed_actions(None, &f), ["accept", "circuit_open"]);
    assert_eq!(
        allowed_actions(Some(&t), &f),
        [
            "accept",
            "circuit_open",
            "continue",
            "correct",
            "retry",
            "reassign",
            "escalate"
        ]
    );
    // Out of rounds: nothing follows up; a still-running task can continue.
    let spent = TaskProgress { round: 3, ..t };
    assert_eq!(
        allowed_actions(Some(&spent), &f),
        ["accept", "circuit_open", "continue"]
    );
    // A failed task with no follow-up left only has the two.
    let failed = ActionFacts {
        task_terminal: true,
        ..f
    };
    assert_eq!(
        allowed_actions(Some(&spent), &failed),
        ["accept", "circuit_open"]
    );
    // A completed one can still continue.
    let done = ActionFacts {
        task_terminal: true,
        task_completed: true,
        ..f
    };
    assert!(allowed_actions(Some(&spent), &done).contains(&"continue"));
    // Failed with a retry left: continue comes from the retry.
    assert_eq!(
        allowed_actions(
            Some(&TaskProgress {
                corrections: 1,
                escalation_used: true,
                ..t
            }),
            &ActionFacts {
                allow_reassign: false,
                ..failed
            }
        ),
        ["accept", "circuit_open", "continue", "retry"]
    );
    assert!(delegated_status_terminal("timed_out"));
    assert!(!delegated_status_terminal("running"));
}

#[test]
fn supersede_and_handled() {
    use time::macros::datetime;
    let t1 = Some(datetime!(2024-01-01 00:00 UTC));
    let t2 = Some(datetime!(2024-01-02 00:00 UTC));
    assert!(checkpoint_supersedes_pending_review(None, (0, None)));
    assert!(!checkpoint_supersedes_pending_review(
        Some((5, t1)),
        (5, t2)
    ));
    assert!(!checkpoint_supersedes_pending_review(
        Some((5, t1)),
        (6, None)
    ));
    assert!(checkpoint_supersedes_pending_review(
        Some((5, None)),
        (6, t1)
    ));
    assert!(checkpoint_supersedes_pending_review(Some((5, t1)), (6, t2)));
    assert!(!checkpoint_supersedes_pending_review(
        Some((5, t2)),
        (6, t1)
    ));
    assert!(!checkpoint_supersedes_pending_review(
        Some((5, t1)),
        (6, t1)
    ));
    assert!(worker_snapshot_already_handled(3, 3));
    assert!(!worker_snapshot_already_handled(0, 3));
    assert!(!worker_snapshot_already_handled(4, 3));
}

#[test]
fn recent_signatures() {
    let mut recent = Vec::new();
    record_recent_tool_signatures(&mut recent, &[]);
    record_recent_tool_signatures(&mut recent, &[" ".to_string()]);
    assert!(recent.is_empty());
    let names: Vec<String> = (0..20).map(|i| format!("Tool{i}")).collect();
    record_recent_tool_signatures(&mut recent, &names);
    assert_eq!(recent.len(), 12);
    assert!(recent[0].starts_with("tool8#"));
    record_recent_tool_signatures(&mut recent, &["Read#ABC".to_string()]);
    assert_eq!(recent.len(), 12);
    assert_eq!(recent.last().unwrap(), "read#abc");
}
