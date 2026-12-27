//! The pure reading of inbound client messages: which action, which
//! message, which context, and whether a compaction is asked for.

use cursor_backend::intent_extract::{
    conversation_action_is_resume, conversation_action_is_summarize,
    conversation_action_starts_run, extract_conversation_action_request_context,
    extract_user_message, inbound_conversation_action, is_cursor_summarize_command,
    parse_manual_compaction_directive, resolve_inbound_manual_compaction,
};
use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentRunRequest, ConversationAction, ResumeAction, SelectedCursorCommand,
    SummarizeAction, UserMessage, UserMessageAction,
};

fn action_message(action: Action) -> AgentClientMessage {
    AgentClientMessage {
        message: Some(ClientMessage::ConversationAction(ConversationAction {
            action: Some(action),
            ..Default::default()
        })),
    }
}

fn run_message(action: Action) -> AgentClientMessage {
    AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            action: Some(ConversationAction {
                action: Some(action),
                ..Default::default()
            }),
            ..Default::default()
        })),
    }
}

fn user_action(text: &str) -> Action {
    Action::UserMessageAction(UserMessageAction {
        user_message: Some(UserMessage {
            text: text.into(),
            ..Default::default()
        }),
        ..Default::default()
    })
}

#[test]
fn the_user_message_comes_out_of_run_request_actions() {
    let message = run_message(user_action("hello"));
    assert_eq!(
        extract_user_message(&message).map(|m| m.text.as_str()),
        Some("hello")
    );
    // A resume carries no user message.
    let resume = run_message(Action::ResumeAction(ResumeAction::default()));
    assert!(extract_user_message(&resume).is_none());
    // Neither does a bare conversation action wrapper (Go reads the run
    // request only).
    let direct = action_message(user_action("hi"));
    assert!(extract_user_message(&direct).is_none());
}

#[test]
fn actions_classify_the_way_go_switches() {
    assert!(conversation_action_is_resume(Some(&ConversationAction {
        action: Some(Action::ResumeAction(ResumeAction::default())),
        ..Default::default()
    })));
    assert!(conversation_action_is_summarize(Some(
        &ConversationAction {
            action: Some(Action::SummarizeAction(SummarizeAction::default())),
            ..Default::default()
        }
    )));
    for action in [
        user_action("x"),
        Action::ResumeAction(ResumeAction::default()),
        Action::SummarizeAction(SummarizeAction::default()),
    ] {
        assert!(
            conversation_action_starts_run(Some(&ConversationAction {
                action: Some(action),
                ..Default::default()
            })),
            "message, resume and summarize all start a run"
        );
    }
}

#[test]
fn the_inbound_action_rides_either_door() {
    let direct = action_message(Action::ResumeAction(ResumeAction::default()));
    assert!(inbound_conversation_action(&direct).is_some());
    let inside = run_message(Action::ResumeAction(ResumeAction::default()));
    assert!(inbound_conversation_action(&inside).is_some());
    let empty = AgentClientMessage { message: None };
    assert!(inbound_conversation_action(&empty).is_none());
}

#[test]
fn the_summarize_directive_parses_exactly() {
    assert_eq!(
        parse_manual_compaction_directive("/summarize"),
        Some("".into())
    );
    assert_eq!(
        parse_manual_compaction_directive("/summarize  focus on tests "),
        Some("focus on tests".into()),
        "the instruction is trimmed"
    );
    assert_eq!(parse_manual_compaction_directive("/summarizeX"), None);
    assert_eq!(parse_manual_compaction_directive("hello"), None);
}

#[test]
fn summarize_commands_match_by_name_or_content() {
    assert!(is_cursor_summarize_command(&SelectedCursorCommand {
        name: "Glass-Action-Summarize".into(),
        ..Default::default()
    }));
    assert!(is_cursor_summarize_command(&SelectedCursorCommand {
        content: "/summarize".into(),
        ..Default::default()
    }));
    assert!(!is_cursor_summarize_command(&SelectedCursorCommand {
        name: "other".into(),
        content: "nothing".into(),
        ..Default::default()
    }));
}

#[test]
fn manual_compaction_resolution_follows_go() {
    // Directive text wins.
    let message = run_message(user_action("/summarize keep the API bits"));
    let user = extract_user_message(&message);
    assert_eq!(
        resolve_inbound_manual_compaction(&message, user),
        Some("keep the API bits".into())
    );
    // Non-empty plain text never asks, even with a summarize command.
    let plain = run_message(user_action("hello"));
    assert_eq!(
        resolve_inbound_manual_compaction(&plain, extract_user_message(&plain)),
        None
    );
    // A summarize action with no directive text asks with no instruction.
    let action = action_message(Action::SummarizeAction(SummarizeAction::default()));
    assert_eq!(
        resolve_inbound_manual_compaction(&action, None),
        Some("".into())
    );
    // Empty text with a summarize cursor command asks.
    let mut with_command = user_action("");
    if let Action::UserMessageAction(item) = &mut with_command
        && let Some(user_message) = item.user_message.as_mut()
    {
        user_message.selected_context = Some(cursor_proto::agent::v1::SelectedContext {
            cursor_commands: vec![SelectedCursorCommand {
                content: "/summarize from the command".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    let message = run_message(with_command);
    assert_eq!(
        resolve_inbound_manual_compaction(&message, extract_user_message(&message)),
        Some("from the command".into())
    );
}

#[test]
fn request_context_extraction_covers_every_carrier() {
    use cursor_proto::agent::v1::RequestContext;
    let action = ConversationAction {
        action: Some(Action::ResumeAction(ResumeAction {
            request_context: Some(RequestContext::default()),
        })),
        ..Default::default()
    };
    assert!(extract_conversation_action_request_context(&action).is_some());
    let cancel = ConversationAction {
        action: Some(Action::CancelAction(Default::default())),
        ..Default::default()
    };
    assert!(extract_conversation_action_request_context(&cancel).is_none());
}
