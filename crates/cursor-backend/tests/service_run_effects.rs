use cursor_backend::broker::{Broker, Phase};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::runtime::Runtime;
use cursor_backend::service_cancel::PendingExec;
use cursor_backend::service_run::{Outcome, Persist, handle_run};
use cursor_backend::service_run_effects::{RunRequest, StreamRun, TurnPlan};
use cursor_proto::agent::v1::AgentMode;

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan(prewarm: bool, persist: Persist) -> TurnPlan {
    TurnPlan {
        request_id: "r1".into(),
        conversation_id: "conv1".into(),
        turn_seq: 1,
        model_id: "m".into(),
        model_name: "M".into(),
        mode: AgentMode::Agent,
        latest_user_text: "hi".into(),
        prewarm,
        reuse_active: false,
        persist,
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

#[tokio::test]
async fn run_saves_opens_and_asks_for_the_provider() {
    let root = temp_root("run-effects");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    let mut runtime: Runtime<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Runtime::default();
    runtime.bridges.interactions.insert(
        "old".into(),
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
    let mut effects = StreamRun {
        store: &store,
        broker: &broker,
        runtime: &mut runtime,
        plan: plan(false, Persist::Save),
        requests: Vec::new(),
        saved: None,
    };
    assert_eq!(handle_run(&mut effects), Ok(Outcome::Started));
    assert_eq!(
        effects.requests,
        [
            RunRequest::ReplaceCheckpoint,
            RunRequest::PublishCheckpointForce,
            RunRequest::StartProvider
        ]
    );
    assert_eq!(effects.saved.as_ref().unwrap().entries.len(), 1);
    assert_eq!(store.load("conv1").unwrap().unwrap().entries.len(), 1);
    assert_eq!(
        broker.with("r1", |s| (s.turn_seq, s.phase)),
        Some((1, Phase::Idle))
    );
    assert_eq!(runtime.bridges.count(), 0, "the old turn's state is gone");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn prewarm_stops_before_the_provider_and_memory_skips_the_store() {
    let root = temp_root("run-effects-prewarm");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    let mut runtime: Runtime<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Runtime::default();
    let mut effects = StreamRun {
        store: &store,
        broker: &broker,
        runtime: &mut runtime,
        plan: plan(true, Persist::Memory),
        requests: Vec::new(),
        saved: None,
    };
    assert_eq!(handle_run(&mut effects), Ok(Outcome::Prewarmed));
    assert!(!effects.requests.contains(&RunRequest::StartProvider));
    assert_eq!(effects.saved.as_ref().unwrap().entries.len(), 1);
    assert!(store.load("conv1").unwrap().is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn reuse_and_rewind() {
    let root = temp_root("run-effects-reuse");
    let store = ConversationFileStore::new(&root);
    let broker = Broker::new();
    let mut runtime: Runtime<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Runtime::default();
    let mut p = plan(false, Persist::Save);
    p.reuse_active = true;
    let mut effects = StreamRun {
        store: &store,
        broker: &broker,
        runtime: &mut runtime,
        plan: p,
        requests: vec![],
        saved: None,
    };
    assert_eq!(handle_run(&mut effects), Ok(Outcome::Reused));
    assert!(effects.requests.is_empty() && broker.with("r1", |_| ()).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn rewind_replaces_history_and_resets_state() {
    let root = temp_root("run-effects-rewind");
    let store = ConversationFileStore::new(&root);
    // An older conversation with two entries and some state to be dropped.
    let old = |seq: i64, request: &str| HistoryEntry {
        turn_seq: seq,
        request_id: request.into(),
        role: "user".into(),
        kind: "user_message".into(),
        ..HistoryEntry::default()
    };
    store
        .append("conv1", vec![old(1, "a"), old(2, "b")])
        .unwrap();
    store
        .update_meta("conv1", |c| {
            c.token_details_used_tokens = 99;
            c.usage_anchor_tokens = 5;
            c.auto_compaction_pending = true;
            c.mode = "agent".into();
            c.imported_turn_ids = vec![vec![1], vec![2], vec![3]];
            Ok(())
        })
        .unwrap();
    let source = store.load("conv1").unwrap();
    let broker = Broker::new();
    let mut runtime: Runtime<PendingExec, cursor_backend::bridge::interaction::PendingInteraction> =
        Runtime::default();
    let mut p = plan(false, Persist::Rewind);
    p.turn_seq = 2;
    p.entries[0].turn_seq = 2;
    p.conversation = source;
    p.rewind_prefix = vec![old(1, "a")];
    p.client_turn_count = Some(2);
    let mut effects = StreamRun {
        store: &store,
        broker: &broker,
        runtime: &mut runtime,
        plan: p,
        requests: vec![],
        saved: None,
    };
    assert_eq!(handle_run(&mut effects), Ok(Outcome::Started));
    let loaded = store.load("conv1").unwrap().unwrap();
    assert_eq!(loaded.entries.len(), 2);
    assert_eq!(loaded.entries[0].request_id, "a");
    assert_eq!(loaded.entries[1].request_id, "r1");
    assert_eq!(loaded.token_details_used_tokens, 0);
    assert_eq!(loaded.usage_anchor_tokens, 0);
    assert!(!loaded.auto_compaction_pending);
    assert_eq!(loaded.token_details_max_tokens, 64000);
    assert_eq!(loaded.current_loop_id, "2:r1");
    assert_eq!(loaded.current_loop_status, "running");
    assert_eq!(loaded.current_turn_seq, 2);
    assert_eq!(loaded.imported_turn_ids, vec![vec![1u8], vec![2u8]]);
    assert_eq!(loaded.mode, "agent");
    let _ = std::fs::remove_dir_all(&root);
}
