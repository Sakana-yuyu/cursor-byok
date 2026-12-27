//! The delegation dispatch integration: a Task invocation in multitask mode
//! starts an aggregate through the actor instead of opening a native
//! subagent instruction, and the aggregate's terminal payload comes back
//! through the actor as the exec's result (Go `tryStartDelegatedTask` and
//! the dispatch half of `executeToolCallDispatch`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::actor::Actor;
use cursor_backend::broker::Broker;
use cursor_backend::delegation_dispatch::DelegationHarness;
use cursor_backend::delegation_multitask::Multitask;
use cursor_backend::delegation_runtime::{ModelGroup, RuntimeConfig};
use cursor_backend::delegation_scheduler::{
    Cancel, Config as SchedulerConfig, Executor, Request as SchedulerRequest, Scheduler, TaskResult,
};
use cursor_backend::history::{ConversationFileStore, HistoryEntry};
use cursor_backend::provider_event::ProviderEvent;
use cursor_backend::runtime::Runtime;
use cursor_backend::service_run::Persist;
use cursor_backend::service_run_effects::TurnPlan;
use cursor_backend::stream_driver::{DriverConfig, ProviderLauncher, ProviderStart, StreamDriver};
use cursor_backend::stream_handler::{Requests, StreamCommand, StreamHandler};
use cursor_backend::supervisor_aggregate::{ReviewJob, WorkerRequest};
use cursor_backend::supervisor_coordinator::{Coordinator as Supervisor, ReviewOutcome, Reviewer};
use cursor_backend::supervisor_decision::Decision;
use cursor_backend::turn::Usage;
use cursor_backend::usage_store::UsageStore;
use cursor_proto::agent::v1::agent_server_message::Message as ServerMessage;
use cursor_proto::agent::v1::{AgentMode, interaction_update, kv_server_message};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cursor-backend-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plan(mode: AgentMode) -> TurnPlan {
    let message = cursor_proto::agent::v1::UserMessage {
        text: "hi".into(),
        ..Default::default()
    };
    let payload = cursor_proto::to_json(&message).unwrap().to_string();
    TurnPlan {
        request_id: "r1".into(),
        conversation_id: "conv1".into(),
        turn_seq: 1,
        model_id: "m".into(),
        model_name: "M".into(),
        mode,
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
            payload: serde_json::value::RawValue::from_string(payload).ok(),
            ..HistoryEntry::default()
        }],
        rewind_prefix: Vec::new(),
        normalized_transcripts_folder: String::new(),
        client_turn_count: None,
    }
}

fn task_invocation(call_id: &str) -> cursor_backend::provider_event::ToolInvocation {
    cursor_backend::provider_event::ToolInvocation {
        call_id: call_id.into(),
        tool_name: "Task".into(),
        args_json: r#"{"subagent_type":"generalPurpose","description":"dig","prompt":"dig deep"}"#
            .into(),
        provider_item_id: String::new(),
        provider_call_id: String::new(),
        provider_status: String::new(),
    }
}

struct AcceptReviewer;

impl Reviewer for AcceptReviewer {
    fn review<'a>(
        &'a self,
        _job: ReviewJob,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ReviewOutcome> + Send + 'a>> {
        Box::pin(async {
            Ok(Decision {
                kind: "accept".into(),
                reason: "fine".into(),
                summary: String::new(),
            })
        })
    }
}

#[derive(Default)]
struct FakeProvider {
    starts: Mutex<Vec<ProviderStart>>,
}

impl ProviderLauncher for FakeProvider {
    fn start(&self, start: ProviderStart) {
        self.starts.lock().unwrap().push(start);
    }
}

fn executor() -> Executor<WorkerRequest> {
    Arc::new(
        |_cancel: Cancel, request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move {
                TaskResult {
                    output: format!("output of {}", request.id),
                    error: None,
                    tool_call_count: 1,
                    ..Default::default()
                }
            })
        },
    )
}

/// Workers that never finish: the aggregate stays pending, which is what a
/// duplicate dispatch is tested against.
fn blocking_executor() -> Executor<WorkerRequest> {
    Arc::new(
        |_cancel: Cancel, _request: SchedulerRequest<WorkerRequest>| {
            Box::pin(async move { std::future::pending::<TaskResult>().await })
        },
    )
}

/// Workers that never finish but notice their cancellation.
fn cancel_observing_executor(cancellations: Arc<Mutex<usize>>) -> Executor<WorkerRequest> {
    Arc::new(
        move |mut cancel: Cancel, _request: SchedulerRequest<WorkerRequest>| {
            let cancellations = cancellations.clone();
            Box::pin(async move {
                cancel.cancelled().await;
                *cancellations.lock().unwrap() += 1;
                std::future::pending::<TaskResult>().await
            })
        },
    )
}

fn config() -> RuntimeConfig {
    RuntimeConfig {
        enabled: true,
        groups: vec![ModelGroup {
            id: "g".into(),
            enabled: true,
            model_ids: vec!["m".into()],
            execution_mode: "local".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

struct Rig {
    actor: Actor<StreamCommand, String>,
    requests: Arc<Mutex<Requests>>,
    broker: Broker,
    store: Arc<ConversationFileStore>,
    provider: Arc<FakeProvider>,
    driver: StreamDriver<Arc<FakeProvider>>,
}

fn rig(name: &str, with_delegation: bool) -> Rig {
    rig_with(name, with_delegation, executor())
}

fn rig_with(name: &str, with_delegation: bool, executor: Executor<WorkerRequest>) -> Rig {
    let root = temp_root(name);
    let store = Arc::new(ConversationFileStore::new(&root));
    let broker = Broker::new();
    let requests = Arc::new(Mutex::new(Requests::default()));
    let scheduler = Scheduler::new(SchedulerConfig::default(), executor);
    let supervisor = Supervisor::new(scheduler.clone(), Arc::new(AcceptReviewer));
    let multitask = Multitask::new(scheduler, supervisor);
    let harness = DelegationHarness::new(multitask, config());
    let handler = StreamHandler {
        request_id: "r1".into(),
        store: store.clone(),
        broker: broker.clone(),
        runtime: Runtime::default(),
        checkpoint_initialized: false,
        requests: requests.clone(),
        compiler: cursor_backend::prompt_compile::DefaultCompiler {
            today: String::new(),
            sections: Default::default(),
        },
        delegation: with_delegation.then_some(DelegationHarness {
            multitask: harness.multitask.clone(),
            mirror: harness.mirror.clone(),
            config: harness.config.clone(),
        }),
    };
    let actor = Actor::spawn(handler);
    harness.mirror.attach(actor.clone());
    let provider = Arc::new(FakeProvider::default());
    let driver = StreamDriver::new(
        "r1",
        store.clone(),
        Arc::new(UsageStore::new(root.to_str().unwrap())),
        broker.clone(),
        provider.clone(),
        DriverConfig::default(),
    );
    Rig {
        actor,
        requests,
        broker,
        store,
        provider,
        driver,
    }
}

async fn run_and_drive(rig: &Rig, mode: AgentMode) {
    rig.actor
        .post_wait(StreamCommand::Run(Box::new(plan(mode))))
        .await
        .unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
}

fn server_events(rig: &Rig) -> Vec<ServerMessage> {
    rig.broker
        .read("r1", 0)
        .unwrap()
        .into_iter()
        .filter_map(|event| event.message.and_then(|message| message.message))
        .collect()
}

fn answer_blob_writes(rig: &Rig, before: usize) -> usize {
    let events = server_events(rig);
    let mut answered = 0;
    for event in &events[before..] {
        if let ServerMessage::KvServerMessage(kv) = event
            && matches!(kv.message, Some(kv_server_message::Message::SetBlobArgs(_)))
        {
            rig.driver.answer_blob(kv.id, None).unwrap();
            answered += 1;
        }
    }
    answered
}

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn positions(events: &[ServerMessage]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut execs = Vec::new();
    let mut started = Vec::new();
    let mut completed = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if let ServerMessage::ExecServerMessage(_) = event {
            execs.push(index);
        }
        if let ServerMessage::InteractionUpdate(update) = event {
            match update.message.as_ref() {
                Some(interaction_update::Message::ToolCallStarted(_)) => started.push(index),
                Some(interaction_update::Message::ToolCallCompleted(_)) => completed.push(index),
                _ => {}
            }
        }
    }
    (execs, started, completed)
}

#[tokio::test(start_paused = true)]
async fn a_task_in_multitask_mode_runs_delegated_and_completes_through_the_actor() {
    let rig = rig("stream-delegation-dispatch", true);
    run_and_drive(&rig, AgentMode::Multitask).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();

    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();
    // The pass ends waiting for the aggregate, as a tool pass does.
    start
        .emit(ProviderEvent::TurnFinished {
            finish_reason: "tool_use".into(),
            usage: Usage {
                input_tokens: 10,
                usage_present: true,
                ..Usage::default()
            },
        })
        .await
        .unwrap();
    start.done(false).await.unwrap();
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();

    // The aggregate starts: a started card for the Task, but no exec
    // instruction — the aggregate is internal, the client never runs it.
    until("the aggregate to be registered", || {
        server_events(&rig)
            .iter()
            .any(|event| matches!(event, ServerMessage::InteractionUpdate(update) if update
                .message
                .as_ref()
                .is_some_and(|message| matches!(message, interaction_update::Message::ToolCallStarted(_)))))
    })
    .await;
    let (execs, started, _) = positions(&server_events(&rig));
    assert!(
        execs.is_empty(),
        "no native exec instruction is published for a delegated Task"
    );
    assert_eq!(started.len(), 1, "the started card is published");

    // The worker finishes, the awaiter delivers, the actor completes the
    // exec: a completed card appears and the turn is resumed.
    until("the aggregate completion to be delivered", || {
        !positions(&server_events(&rig)).2.is_empty()
    })
    .await;
    let events = server_events(&rig);
    let (_, _, completed) = positions(&events);
    assert_eq!(completed.len(), 1, "events: {events:?}");

    // The result landed in the history as the Task's tool result.
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result" && entry.tool_call_id == "c1"),
        "a tool_result entry for the Task is written"
    );

    // And the turn goes on: once the resume request is drained a second
    // provider pass begins.
    rig.driver.drain(&rig.actor, &rig.requests).await.unwrap();
    until("the turn to resume", || {
        rig.provider.starts.lock().unwrap().len() >= 2
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_task_in_agent_mode_takes_the_native_path() {
    let rig = rig("stream-delegation-native", true);
    run_and_drive(&rig, AgentMode::Agent).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();

    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();

    // Outside multitask mode the delegation harness is present but the call
    // goes native: the subagent exec instruction reaches the client.
    until("the native exec instruction", || {
        !positions(&server_events(&rig)).0.is_empty()
    })
    .await;
    let (execs, _, _) = positions(&server_events(&rig));
    assert_eq!(execs.len(), 1, "the native instruction is published");
}

#[tokio::test(start_paused = true)]
async fn a_second_dispatch_of_the_same_call_is_an_error_not_a_second_aggregate() {
    // Blocking workers keep the first aggregate pending, so the duplicate
    // dispatch meets a live aggregate rather than a completed exec.
    let rig = rig_with("stream-delegation-duplicate", true, blocking_executor());
    run_and_drive(&rig, AgentMode::Multitask).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();

    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();
    until("the first aggregate to start", || {
        !positions(&server_events(&rig)).1.is_empty()
    })
    .await;
    let completed_before = positions(&server_events(&rig)).2.len();

    // The same call arriving again does not start a second aggregate; the
    // call is answered with the duplication error instead.
    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();
    until("the duplicate to be answered", || {
        positions(&server_events(&rig)).2.len() > completed_before
    })
    .await;
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    let result = loaded
        .entries
        .iter()
        .find(|entry| entry.kind == "tool_result" && entry.tool_call_id == "c1")
        .expect("the duplicate is answered with a tool result");
    let payload = result.payload.as_ref().unwrap().get().to_owned();
    assert!(
        payload.contains("already exists"),
        "the duplication error is the answer: {payload}"
    );
    // And no second aggregate ever delivers.
    let completed = positions(&server_events(&rig)).2.len();
    assert_eq!(completed, completed_before + 1);
}

#[tokio::test(start_paused = true)]
async fn without_a_harness_the_task_takes_the_native_path() {
    let rig = rig("stream-delegation-absent", false);
    run_and_drive(&rig, AgentMode::Multitask).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();

    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();
    until("the native exec instruction", || {
        !positions(&server_events(&rig)).0.is_empty()
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_canceled_stream_cancels_the_aggregate_and_nothing_is_delivered() {
    let cancellations = Arc::new(Mutex::new(0usize));
    let rig = rig_with(
        "stream-delegation-cancel",
        true,
        cancel_observing_executor(cancellations.clone()),
    );
    run_and_drive(&rig, AgentMode::Multitask).await;
    assert!(answer_blob_writes(&rig, 0) >= 1);
    let start = rig.provider.starts.lock().unwrap()[0].clone();

    start
        .emit(ProviderEvent::ToolInvocation(task_invocation("c1")))
        .await
        .unwrap();
    until("the aggregate to start", || {
        !positions(&server_events(&rig)).1.is_empty()
    })
    .await;

    // The user stops the stream: the aggregate is canceled with it, its
    // workers are canceled in the scheduler, and no payload is delivered.
    rig.actor
        .post_wait(StreamCommand::Cancel(
            cursor_backend::service_cancel::CancelIntent {
                request_id: "r1".into(),
                reason: "stop".into(),
                terminal_status: String::new(),
            },
        ))
        .await
        .unwrap();
    until("the worker cancellation", || {
        *cancellations.lock().unwrap() >= 1
    })
    .await;

    // Even after time passes there is no completed card and no tool result:
    // a canceled aggregate delivers nothing (Go `awaitAggregate`).
    for _ in 0..50 {
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(10)).await;
    }
    let events = server_events(&rig);
    assert!(
        positions(&events).2.is_empty(),
        "no completion is delivered: {events:?}"
    );
    let loaded = rig.store.load("conv1").unwrap().unwrap();
    assert!(
        !loaded
            .entries
            .iter()
            .any(|entry| entry.kind == "tool_result" && entry.tool_call_id == "c1"),
        "no tool result is written for the canceled aggregate"
    );
}
