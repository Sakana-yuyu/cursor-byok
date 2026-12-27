use cursor_backend::broker::{Broker, Opening};
use cursor_backend::history::ConversationFileStore;
use cursor_backend::pending::Bridges;
use cursor_backend::service_cancel::{CancelIntent, PendingExec, handle_cancel};
use cursor_backend::service_cancel_effects::{Outbound, StreamCancel};

fn exec(id: &str, kind: &'static str, state: &str) -> PendingExec {
    PendingExec {
        message_id: 7,
        exec_id: id.into(),
        kind,
        stream_state: state.into(),
        ..PendingExec::default()
    }
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

#[tokio::test]
async fn checkpointed_cancel_writes_history_and_collects_requests() {
    let root = temp_root("cancel-effects");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    let mut open = Opening::new("r1");
    open.conversation_id = "conv1";
    open.turn_seq = 2;
    broker.open(open).unwrap();
    let mut bridges: Bridges<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Bridges::default();
    for e in [
        exec("a", "shell", ""),
        exec("b", "subagent", ""),
        exec("c", "shell", "backgrounded"),
    ] {
        bridges.execs.insert(e.exec_id.clone(), e);
    }
    bridges.interactions.insert(
        "i".into(),
        cursor_backend::bridge::interaction::PendingInteraction {
            message_id: 1,
            tool_call_id: "t".into(),
            request: cursor_backend::bridge::interaction::Request::AskQuestion(Default::default()),
            provider_pass: 0,
            model_call_id: String::new(),
            args_json: String::new(),
            reasoning_content: String::new(),
            kind: "ask_question".into(),
        },
    );
    let mut effects = StreamCancel {
        store: &store,
        conversation_id: "conv1",
        bridges: &mut bridges,
        checkpoint_initialized: true,
        outbox: Vec::new(),
    };
    let intent = CancelIntent {
        request_id: "r1".into(),
        reason: "stop".into(),
        terminal_status: String::new(),
    };
    handle_cancel(&broker, &mut effects, &intent).unwrap();
    assert_eq!(
        effects.outbox,
        [
            Outbound::CancelStreamDelegations,
            Outbound::CloseInteractions {
                reason: "stop".into()
            },
            Outbound::ExecAbort {
                exec_id: "a".into(),
                message_id: 7
            },
            Outbound::CancelSubagent {
                exec_id: "b".into(),
                follow_up: false
            },
            Outbound::ExecAbort {
                exec_id: "b".into(),
                message_id: 7
            },
            Outbound::CheckpointCancel {
                message: "stop".into()
            },
            Outbound::FlushCheckpoint,
        ]
    );
    assert_eq!(bridges.count(), 0);
    let conversation = store.load("conv1").unwrap().unwrap();
    assert_eq!(conversation.entries.len(), 1);
    assert_eq!(conversation.entries[0].turn_seq, 2);
    assert_eq!(conversation.entries[0].kind, "metadata");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cancel_without_checkpoint_leaves_history_alone() {
    let root = temp_root("cancel-effects-bare");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    broker.open(Opening::new("r2")).unwrap();
    let mut bridges: Bridges<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Bridges::default();
    let mut effects = StreamCancel {
        store: &store,
        conversation_id: "conv2",
        bridges: &mut bridges,
        checkpoint_initialized: false,
        outbox: Vec::new(),
    };
    let intent = CancelIntent {
        request_id: "r2".into(),
        ..CancelIntent::default()
    };
    handle_cancel(&broker, &mut effects, &intent).unwrap();
    assert_eq!(
        effects.outbox,
        [
            Outbound::CancelStreamDelegations,
            Outbound::TurnEnded,
            Outbound::DrainRunQueue
        ]
    );
    assert!(store.load("conv2").unwrap().is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn deliver_sends_what_the_broker_can() {
    use cursor_backend::service_cancel_effects::deliver;
    let broker = Broker::new();
    broker.open(Opening::new("r3")).unwrap();
    let left = deliver(
        &broker,
        "r3",
        vec![
            Outbound::CancelStreamDelegations,
            Outbound::ExecAbort {
                exec_id: "a".into(),
                message_id: 5,
            },
            Outbound::TurnEnded,
            Outbound::DrainRunQueue,
        ],
    );
    assert_eq!(
        left,
        [Outbound::CancelStreamDelegations, Outbound::DrainRunQueue]
    );
    let events = broker.read("r3", 0).unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.message.is_some()));
    // A stream that is gone is not an error.
    assert!(deliver(&broker, "nope", vec![Outbound::TurnEnded]).is_empty());
}
