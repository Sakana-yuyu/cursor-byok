use std::sync::{Arc, Mutex};

use cursor_backend::actor::{Actor, PostError};
use cursor_backend::broker::{Broker, Status};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::runtime::Runtime;
use cursor_backend::service_cancel::CancelIntent;
use cursor_backend::service_cancel_effects::Outbound;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::{RunRequest, TurnPlan};
use cursor_backend::stream_handler::{Requests, StreamCommand, StreamHandler};
use cursor_proto::agent::v1::AgentMode;

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan() -> TurnPlan {
    TurnPlan {
        request_id: "r1".into(),
        conversation_id: "conv1".into(),
        turn_seq: 1,
        model_id: "m".into(),
        model_name: "M".into(),
        mode: AgentMode::Agent,
        latest_user_text: "hi".into(),
        prewarm: false,
        reuse_active: false,
        persist: Persist::Save,
        conversation: None,
        entries: vec![HistoryEntry {
            turn_seq: 1,
            request_id: "r1".into(),
            role: "user".into(),
            kind: "user_message".into(),
            ..HistoryEntry::default()
        }],
        rewind_prefix: Vec::new(),
        normalized_transcripts_folder: String::new(),
        client_turn_count: None,
    }
}

fn handler(
    root: &std::path::Path,
    checkpoint: bool,
) -> (StreamHandler, Arc<Mutex<Requests>>, Broker) {
    let broker = Broker::new();
    let requests = Arc::new(Mutex::new(Requests::default()));
    let handler = StreamHandler {
        request_id: "r1".into(),
        store: Arc::new(ConversationFileStore::new(root)),
        broker: broker.clone(),
        runtime: Runtime::default(),
        checkpoint_initialized: checkpoint,
        requests: requests.clone(),
        compiler: cursor_backend::prompt_compile::DefaultCompiler {
            today: String::new(),
            sections: Default::default(),
        },
        delegation: None,
    };
    (handler, requests, broker)
}

#[tokio::test]
async fn run_then_cancel_through_the_actor() {
    let root = temp_root("stream-handler");
    let (handler, requests, broker) = handler(&root, false);
    let actor = Actor::spawn(handler);
    actor
        .post_wait(StreamCommand::Run(Box::new(plan())))
        .await
        .unwrap();
    assert_eq!(
        requests.lock().unwrap().run,
        [
            RunRequest::ReplaceCheckpoint,
            RunRequest::PublishCheckpointForce,
            RunRequest::StartProvider
        ]
    );
    assert!(!actor.is_done());
    // The conversation was saved, so the cancel writes to the history and
    // leaves ending the stream to the checkpoint.
    let intent = CancelIntent {
        request_id: "r1".into(),
        reason: "stop".into(),
        terminal_status: String::new(),
    };
    actor
        .post_wait(StreamCommand::Cancel(intent))
        .await
        .unwrap();
    let outbound = requests.lock().unwrap().outbound.clone();
    assert_eq!(outbound.first(), Some(&Outbound::CancelStreamDelegations));
    assert!(outbound.contains(&Outbound::FlushCheckpoint));
    let loaded = ConversationFileStore::new(&root)
        .load("conv1")
        .unwrap()
        .unwrap();
    assert_eq!(loaded.entries.len(), 2);
    assert_eq!(broker.with("r1", |s| s.status), Some(Status::Created));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cancel_without_checkpoint_ends_the_stream_and_the_actor() {
    let root = temp_root("stream-handler-bare");
    let (handler, requests, broker) = handler(&root, false);
    // The stream exists, but no run has set up its checkpoint.
    broker
        .open(cursor_backend::broker::Opening::new("r1"))
        .unwrap();
    let actor = Actor::spawn(handler);
    let intent = CancelIntent {
        request_id: "r1".into(),
        ..CancelIntent::default()
    };
    actor
        .post_wait(StreamCommand::Cancel(intent))
        .await
        .unwrap();
    assert_eq!(broker.with("r1", |s| s.status), Some(Status::Canceled));
    // Told to the client already; only what belongs to others is left.
    assert_eq!(
        requests.lock().unwrap().outbound,
        [Outbound::CancelStreamDelegations, Outbound::DrainRunQueue]
    );
    // The actor stops after its last command; a further one finds it gone.
    let mut gone = false;
    for _ in 0..50 {
        if actor.is_done() {
            gone = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(gone);
    let again = CancelIntent {
        request_id: "r1".into(),
        ..CancelIntent::default()
    };
    assert_eq!(
        actor
            .post_wait(StreamCommand::Cancel(again))
            .await
            .unwrap_err(),
        PostError::Interrupted
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn provider_events_are_applied_only_for_the_current_token() {
    use cursor_backend::provider_event::ProviderEvent;
    let root = temp_root("stream-handler-provider");
    let (handler, _requests, broker) = handler(&root, false);
    broker
        .open(cursor_backend::broker::Opening::new("r1"))
        .unwrap();
    broker.with("r1", |s| s.provider_token = 3);
    let actor = Actor::spawn(handler);
    let text = |t: &str| ProviderEvent::TextDelta(t.into());
    for token in [0, 2] {
        actor
            .post_wait(StreamCommand::Provider {
                token,
                event: text("stale"),
            })
            .await
            .unwrap();
    }
    assert!(broker.read("r1", 0).unwrap().is_empty());
    actor
        .post_wait(StreamCommand::Provider {
            token: 3,
            event: text("fresh"),
        })
        .await
        .unwrap();
    assert_eq!(broker.read("r1", 0).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

fn open_with_token(broker: &Broker, token: u64) {
    broker
        .open(cursor_backend::broker::Opening::new("r1"))
        .unwrap();
    broker.with("r1", |s| {
        s.provider_token = token;
        s.provider_active = true;
    });
}

#[tokio::test]
async fn done_with_a_finished_reply_asks_the_driver_to_complete() {
    use cursor_backend::done::DoneAttempt;
    use cursor_backend::provider_event::ProviderEvent;
    use cursor_backend::turn::Usage;
    let root = temp_root("stream-handler-done");
    let (handler, requests, broker) = handler(&root, false);
    open_with_token(&broker, 4);
    let actor = Actor::spawn(handler);
    let send = |event| StreamCommand::Provider { token: 4, event };
    actor
        .post_wait(send(ProviderEvent::TextDelta("answer".into())))
        .await
        .unwrap();
    actor
        .post_wait(send(ProviderEvent::TurnFinished {
            finish_reason: "stop".into(),
            usage: Usage {
                input_tokens: 2,
                ..Usage::default()
            },
        }))
        .await
        .unwrap();
    // A stale done is ignored.
    let stale = StreamCommand::ProviderDone {
        token: 3,
        model_call_id: "m".into(),
        awaiting_user: false,
    };
    actor.post_wait(stale).await.unwrap();
    assert!(requests.lock().unwrap().done.is_empty());
    let done = StreamCommand::ProviderDone {
        token: 4,
        model_call_id: "m1".into(),
        awaiting_user: false,
    };
    actor.post_wait(done).await.unwrap();
    let got = requests.lock().unwrap().done.clone();
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].plan,
        [DoneAttempt::SubagentEmptyStop, DoneAttempt::Complete]
    );
    assert_eq!(got[0].completion.model_call_id, "m1");
    assert_eq!(got[0].completion.request_id, "r1");
    assert_eq!(broker.with("r1", |s| s.provider_active), Some(false));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn done_with_a_tool_asks_to_resume_and_waiting_execs_wait() {
    use cursor_backend::broker::Phase;
    use cursor_backend::done::DoneAttempt;
    use cursor_backend::provider_event::ProviderEvent;
    use cursor_backend::service_cancel::PendingExec;
    use cursor_backend::turn::Usage;
    let root = temp_root("stream-handler-done-tool");
    let (mut h, requests, broker) = handler(&root, false);
    open_with_token(&broker, 1);
    h.runtime.pass.tool_invoked();
    let actor = Actor::spawn(h);
    let finished = ProviderEvent::TurnFinished {
        finish_reason: "tool_use".into(),
        usage: Usage::default(),
    };
    actor
        .post_wait(StreamCommand::Provider {
            token: 1,
            event: finished,
        })
        .await
        .unwrap();
    let done = StreamCommand::ProviderDone {
        token: 1,
        model_call_id: "m".into(),
        awaiting_user: false,
    };
    actor.post_wait(done).await.unwrap();
    assert_eq!(
        requests.lock().unwrap().done[0].plan,
        [
            DoneAttempt::SubagentEmptyStop,
            DoneAttempt::ResumeAfterTools
        ]
    );
    // With an exec waiting for the client, the turn waits instead.
    let root2 = temp_root("stream-handler-done-wait");
    let (mut h, requests, broker) = handler(&root2, false);
    open_with_token(&broker, 1);
    h.runtime.bridges.execs.insert(
        "e".into(),
        PendingExec {
            message_id: 1,
            exec_id: "e".into(),
            kind: "shell",
            ..PendingExec::default()
        },
    );
    let actor = Actor::spawn(h);
    let done = StreamCommand::ProviderDone {
        token: 1,
        model_call_id: "m".into(),
        awaiting_user: false,
    };
    actor.post_wait(done).await.unwrap();
    // Go records the pass's usage and token state for a waiting pass too,
    // and publishes the checkpoint after them: the driver's done
    // consumption does both in that order.
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.done.len(), 1);
        assert!(requests.done[0].plan.is_empty());
        assert_eq!(
            requests.done[0].outbound,
            [cursor_backend::done_effects::DoneOutbound::PublishCheckpoint]
        );
        assert!(requests.run.is_empty());
    }
    assert_eq!(broker.with("r1", |s| s.phase), Some(Phase::WaitingExternal));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&root2);
}

#[tokio::test]
async fn done_with_an_empty_cut_reply_is_recovered_in_the_history() {
    use cursor_backend::done_driver::Handled;
    use cursor_backend::done_effects::DoneOutbound;
    use cursor_backend::provider_event::ProviderEvent;
    use cursor_backend::turn::Usage;
    let root = temp_root("stream-handler-done-cut");
    let (mut h, requests, broker) = handler(&root, false);
    h.store
        .create("c1", cursor_proto::agent::v1::AgentMode::Agent)
        .unwrap();
    h.runtime.recovery.request_max_tokens = 4096;
    open_with_token(&broker, 2);
    broker.with("r1", |s| s.conversation_id = "c1".into());
    let store = h.store.clone();
    let actor = Actor::spawn(h);
    let finished = ProviderEvent::TurnFinished {
        finish_reason: "length".into(),
        usage: Usage::default(),
    };
    actor
        .post_wait(StreamCommand::Provider {
            token: 2,
            event: finished,
        })
        .await
        .unwrap();
    let done = StreamCommand::ProviderDone {
        token: 2,
        model_call_id: "m".into(),
        awaiting_user: false,
    };
    actor.post_wait(done).await.unwrap();
    let got = requests.lock().unwrap().done[0].clone();
    assert_eq!(got.handled, Ok(Handled::RecoveredTruncation));
    assert_eq!(got.outbound.last(), Some(&DoneOutbound::DriveProvider));
    assert!(got.outbound.contains(&DoneOutbound::RequestResume));
    assert!(
        got.outbound
            .contains(&DoneOutbound::RaiseOutputFloor(32768))
    );
    assert_eq!(store.load("c1").unwrap().unwrap().entries.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn done_after_waiting_execs_completes_with_the_earlier_completion() {
    use cursor_backend::done_driver::Handled;
    use cursor_backend::done_effects::DoneOutbound;
    use cursor_backend::provider_event::ProviderEvent;
    use cursor_backend::turn::{Disposition, PendingCompletion, Usage};
    let root = temp_root("stream-handler-done-earlier");
    let (mut h, requests, broker) = handler(&root, false);
    open_with_token(&broker, 5);
    h.runtime.control.completion = Some(PendingCompletion {
        request_id: "r1".into(),
        turn_seq: 1,
        provider_pass: 0,
        disposition: Disposition::CompleteAfterExternal,
        ..PendingCompletion::default()
    });
    let actor = Actor::spawn(h);
    let finished = ProviderEvent::TurnFinished {
        finish_reason: "stop".into(),
        usage: Usage {
            input_tokens: 7,
            ..Usage::default()
        },
    };
    actor
        .post_wait(StreamCommand::Provider {
            token: 5,
            event: finished,
        })
        .await
        .unwrap();
    let done = StreamCommand::ProviderDone {
        token: 5,
        model_call_id: "m9".into(),
        awaiting_user: false,
    };
    actor.post_wait(done).await.unwrap();
    let got = requests.lock().unwrap().done[0].clone();
    assert_eq!(got.handled, Ok(Handled::Completed));
    assert_eq!(got.completion.model_call_id, "m9");
    assert_eq!(got.completion.usage.input_tokens, 7);
    assert_eq!(
        got.completion.disposition,
        Disposition::CompleteAfterExternal
    );
    assert!(matches!(
        got.outbound.as_slice(),
        [DoneOutbound::CompleteTurn(_)]
    ));
    let _ = std::fs::remove_dir_all(&root);
}
