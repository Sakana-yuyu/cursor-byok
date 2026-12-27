//! The mode extraction of inbound intents, against the Go priority and
//! validation.

use cursor_backend::intent_extract::{
    ModeSource, extract_conversation_action_mode, extract_prewarm_mode, extract_run_mode,
    is_supported_active_mode, resolve_explicit_mode,
};
use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, AgentRunRequest, ConversationAction, ConversationStateStructure,
    ExecutePlanAction, PrewarmRequest, StartPlanAction, UserMessage, UserMessageAction,
};

fn run_with(action: Option<Action>, user_mode: i32, state_mode: Option<i32>) -> AgentClientMessage {
    let user_message = UserMessage {
        text: "hi".into(),
        mode: user_mode,
        ..Default::default()
    };
    let action = action.unwrap_or(Action::UserMessageAction(UserMessageAction {
        user_message: Some(user_message),
        ..Default::default()
    }));
    AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            action: Some(ConversationAction {
                action: Some(action),
                ..Default::default()
            }),
            conversation_state: state_mode.map(|mode| ConversationStateStructure {
                mode: Some(mode),
                ..Default::default()
            }),
            ..Default::default()
        })),
    }
}

#[test]
fn supported_modes_are_exactly_the_five() {
    for mode in [
        AgentMode::Agent,
        AgentMode::Ask,
        AgentMode::Plan,
        AgentMode::Debug,
        AgentMode::Multitask,
    ] {
        assert!(is_supported_active_mode(mode));
    }
    for mode in [AgentMode::Unspecified, AgentMode::Triage, AgentMode::Custom] {
        assert!(!is_supported_active_mode(mode));
    }
}

#[test]
fn unsupported_modes_error_with_the_proto_name_and_source() {
    let error = resolve_explicit_mode(AgentMode::Triage, ModeSource::UserMessage).unwrap_err();
    assert_eq!(
        error,
        "unsupported active mode: AGENT_MODE_TRIAGE (source=user_message)"
    );
    let (mode, source, explicit) =
        resolve_explicit_mode(AgentMode::Ask, ModeSource::ConversationState).unwrap();
    assert_eq!(mode, AgentMode::Ask);
    assert_eq!(source, ModeSource::ConversationState);
    assert!(explicit);
}

#[test]
fn run_mode_priority_is_action_then_message_then_state() {
    // A start-plan action pins the plan mode regardless of everything else.
    let message = run_with(
        Some(Action::StartPlanAction(StartPlanAction::default())),
        AgentMode::Ask as i32,
        Some(AgentMode::Debug as i32),
    );
    let (mode, source, explicit) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Plan);
    assert_eq!(source, ModeSource::StartPlanAction);
    assert!(explicit);
    // An execute-plan action without an execution mode means agent.
    let message = run_with(
        Some(Action::ExecutePlanAction(ExecutePlanAction::default())),
        AgentMode::Ask as i32,
        None,
    );
    let (mode, source, _) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Agent);
    assert_eq!(source, ModeSource::ExecutePlanAction);
    // An explicit execution mode wins.
    let message = run_with(
        Some(Action::ExecutePlanAction(ExecutePlanAction {
            execution_mode: AgentMode::Debug as i32,
            ..Default::default()
        })),
        AgentMode::Ask as i32,
        None,
    );
    let (mode, _, _) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Debug);
    // The user message's mode beats the conversation state's.
    let message = run_with(None, AgentMode::Ask as i32, Some(AgentMode::Debug as i32));
    let (mode, source, _) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Ask);
    assert_eq!(source, ModeSource::UserMessage);
    // The state's mode applies when the message is silent.
    let message = run_with(None, 0, Some(AgentMode::Debug as i32));
    let (mode, source, _) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Debug);
    assert_eq!(source, ModeSource::ConversationState);
    // Nothing anywhere is an implicit agent mode.
    let message = run_with(None, 0, None);
    let (mode, source, explicit) = extract_run_mode(&message).unwrap();
    assert_eq!(mode, AgentMode::Agent);
    assert_eq!(source, ModeSource::Unknown);
    assert!(!explicit);
}

#[test]
fn prewarm_mode_comes_only_from_the_state() {
    let request = PrewarmRequest {
        conversation_state: Some(ConversationStateStructure {
            mode: Some(AgentMode::Plan as i32),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (mode, source, _) = extract_prewarm_mode(Some(&request)).unwrap();
    assert_eq!(mode, AgentMode::Plan);
    assert_eq!(source, ModeSource::ConversationState);
    let bare = PrewarmRequest::default();
    let (mode, _, explicit) = extract_prewarm_mode(Some(&bare)).unwrap();
    assert_eq!(mode, AgentMode::Agent);
    assert!(!explicit);
}

#[test]
fn conversation_action_mode_reads_actions_then_user_message() {
    let plan = ConversationAction {
        action: Some(Action::StartPlanAction(StartPlanAction::default())),
        ..Default::default()
    };
    let (mode, source, _) = extract_conversation_action_mode(Some(&plan)).unwrap();
    assert_eq!(mode, AgentMode::Plan);
    assert_eq!(source, ModeSource::StartPlanAction);
    let with_mode = ConversationAction {
        action: Some(Action::UserMessageAction(UserMessageAction {
            user_message: Some(UserMessage {
                mode: AgentMode::Ask as i32,
                ..Default::default()
            }),
            ..Default::default()
        })),
        ..Default::default()
    };
    let (mode, source, _) = extract_conversation_action_mode(Some(&with_mode)).unwrap();
    assert_eq!(mode, AgentMode::Ask);
    assert_eq!(source, ModeSource::UserMessage);
    let none = ConversationAction::default();
    let (mode, _, explicit) = extract_conversation_action_mode(Some(&none)).unwrap();
    assert_eq!(mode, AgentMode::Agent);
    assert!(!explicit);
}

#[test]
fn unsupported_modes_error_through_the_extractors() {
    let message = run_with(None, AgentMode::Triage as i32, None);
    assert!(extract_run_mode(&message).is_err());
    let triage_state = PrewarmRequest {
        conversation_state: Some(ConversationStateStructure {
            mode: Some(AgentMode::Triage as i32),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(extract_prewarm_mode(Some(&triage_state)).is_err());
}
