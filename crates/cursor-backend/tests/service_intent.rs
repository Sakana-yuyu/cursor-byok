//! The inbound intent decode, branch by branch against Go.

use cursor_backend::service_intent::{
    ColdSeams, decode_inbound_intent, empty_resume_can_be_ignored, should_ignore_empty_resume,
};
use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::conversation_action::Action;
use cursor_proto::agent::v1::requested_model::ModelParameterValue;
use cursor_proto::agent::v1::selected_image::DataOrBlobId;
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, AgentRunRequest, CancelAction, ConversationAction,
    ConversationStateStructure, PreFetchedBlob, PrewarmRequest, RequestedModel, ResumeAction,
    SelectedContext, SelectedImage, UserMessage, UserMessageAction,
};

fn run_request(conversation_id: &str, action: Action) -> AgentClientMessage {
    AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            conversation_id: Some(conversation_id.into()),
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
fn run_request_errors_on_missing_parts() {
    let empty = AgentClientMessage { message: None };
    assert_eq!(
        decode_inbound_intent("r1", &empty, "run_request", &ColdSeams).unwrap_err(),
        "run_request payload is required"
    );
    let no_id = AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest::default())),
    };
    assert_eq!(
        decode_inbound_intent("r1", &no_id, "run_request", &ColdSeams).unwrap_err(),
        "conversation_id is required in run_request"
    );
}

#[test]
fn a_plain_user_run_decodes_with_defaults() {
    let message = run_request("conv-1", user_action("hello"));
    let intent = decode_inbound_intent("r1", &message, "run_request", &ColdSeams).unwrap();
    assert_eq!(intent.kind, "run");
    assert!(intent.starts_run);
    assert_eq!(intent.conversation_id, "conv-1");
    assert_eq!(intent.model_id, "default", "no requested model falls back");
    assert_eq!(intent.mode, AgentMode::Agent as i32);
    assert!(!intent.has_explicit_mode);
    assert!(!intent.prewarm);
    assert_eq!(
        intent.user_message.as_ref().map(|m| m.text.as_str()),
        Some("hello")
    );
    assert!(intent.manual_compaction.is_none());
}

#[test]
fn blob_only_images_are_hydrated_during_decode() {
    let mut message = run_request("conv-1", user_action("look at this"));
    if let Some(ClientMessage::RunRequest(run)) = message.message.as_mut() {
        run.pre_fetched_blobs = vec![PreFetchedBlob {
            id: b"blob-1".to_vec(),
            value: b"png".to_vec(),
        }];
        if let Some(action) = run.action.as_mut()
            && let Some(Action::UserMessageAction(item)) = action.action.as_mut()
            && let Some(user_message) = item.user_message.as_mut()
        {
            user_message.selected_context = Some(SelectedContext {
                selected_images: vec![SelectedImage {
                    data_or_blob_id: Some(DataOrBlobId::BlobId(b"blob-1".to_vec())),
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
    }
    let intent = decode_inbound_intent("r1", &message, "run_request", &ColdSeams).unwrap();
    let image = &intent
        .user_message
        .as_ref()
        .unwrap()
        .selected_context
        .as_ref()
        .unwrap()
        .selected_images[0];
    assert_eq!(
        image.data_or_blob_id,
        Some(DataOrBlobId::Data(b"png".to_vec())),
        "the decode hydrates pasted blob images"
    );
}

#[test]
fn model_and_effort_and_context_window_decode() {
    let mut message = run_request("conv-1", user_action("hi"));
    if let Some(ClientMessage::RunRequest(run)) = message.message.as_mut() {
        run.requested_model = Some(RequestedModel {
            model_id: "gpt-5:xhigh:context=200000".into(),
            is_variant_string_representation: true,
            max_mode: true,
            ..Default::default()
        });
    }
    let intent = decode_inbound_intent("r1", &message, "run_request", &ColdSeams).unwrap();
    assert_eq!(intent.model_id, "gpt-5");
    assert_eq!(intent.thinking_effort, "xhigh");
    assert!(intent.max_mode);
    assert_eq!(intent.requested_context_window_tokens, 200000);
}

#[test]
fn conflicting_context_tokens_fail_the_decode() {
    let mut message = run_request("conv-1", user_action("hi"));
    if let Some(ClientMessage::RunRequest(run)) = message.message.as_mut() {
        run.requested_model = Some(RequestedModel {
            model_id: "gpt-5:context=200000".into(),
            is_variant_string_representation: true,
            parameters: vec![ModelParameterValue {
                id: "context".into(),
                value: "100000".into(),
            }],
            ..Default::default()
        });
    }
    assert!(decode_inbound_intent("r1", &message, "run_request", &ColdSeams).is_err());
}

#[test]
fn unsupported_modes_fail_the_decode() {
    let mut message = run_request("conv-1", user_action("hi"));
    if let Some(ClientMessage::RunRequest(run)) = message.message.as_mut()
        && let Some(action) = run.action.as_mut()
        && let Some(Action::UserMessageAction(item)) = action.action.as_mut()
        && let Some(user_message) = item.user_message.as_mut()
    {
        user_message.mode = AgentMode::Triage as i32;
    }
    let error = decode_inbound_intent("r1", &message, "run_request", &ColdSeams).unwrap_err();
    assert!(error.contains("unsupported active mode"), "got: {error}");
}

#[test]
fn a_summarize_text_marks_manual_compaction() {
    let message = run_request("conv-1", user_action("/summarize keep the api bits"));
    let intent = decode_inbound_intent("r1", &message, "run_request", &ColdSeams).unwrap();
    assert_eq!(
        intent.manual_compaction.as_deref(),
        Some("keep the api bits")
    );
}

#[test]
fn prewarm_decodes_as_a_run_without_a_user_message() {
    let message = AgentClientMessage {
        message: Some(ClientMessage::PrewarmRequest(PrewarmRequest {
            conversation_id: Some("conv-1".into()),
            conversation_state: Some(ConversationStateStructure {
                mode: Some(AgentMode::Plan as i32),
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    let intent = decode_inbound_intent("r1", &message, "prewarm_request", &ColdSeams).unwrap();
    assert_eq!(intent.kind, "run");
    assert!(intent.prewarm);
    assert_eq!(intent.mode, AgentMode::Plan as i32);
    assert!(intent.user_message.is_none());
    assert_eq!(intent.model_id, "default");
    let empty = AgentClientMessage { message: None };
    assert!(decode_inbound_intent("r1", &empty, "prewarm_request", &ColdSeams).is_err());
}

#[test]
fn a_cancel_action_decodes_with_its_reason() {
    let message = AgentClientMessage {
        message: Some(ClientMessage::ConversationAction(ConversationAction {
            action: Some(Action::CancelAction(CancelAction {
                reason: "user pressed stop".into(),
                ..Default::default()
            })),
            ..Default::default()
        })),
    };
    let intent = decode_inbound_intent("r1", &message, "conversation_action", &ColdSeams).unwrap();
    assert_eq!(intent.kind, "cancel");
    assert_eq!(intent.cancel_reason, "user pressed stop");
}

#[test]
fn a_conversation_action_run_needs_the_active_stream() {
    let message = AgentClientMessage {
        message: Some(ClientMessage::ConversationAction(ConversationAction {
            action: Some(Action::ResumeAction(ResumeAction::default())),
            ..Default::default()
        })),
    };
    // Cold seams: no stream — the decode errors.
    let error =
        decode_inbound_intent("r1", &message, "conversation_action", &ColdSeams).unwrap_err();
    assert_eq!(error, "conversation_action requires active request context");
}

#[test]
fn small_kinds_decode_without_a_payload_check() {
    for (kind, expected) in [
        ("exec_client_message", "exec_result"),
        ("exec_client_control_message", "exec_control"),
        ("interaction_response", "interaction_result"),
        ("kv_client_message", "kv_result"),
        ("client_heartbeat", "metadata"),
    ] {
        let message = AgentClientMessage { message: None };
        let intent = decode_inbound_intent("r1", &message, kind, &ColdSeams).unwrap();
        assert_eq!(intent.kind, expected, "{kind}");
    }
    let message = AgentClientMessage { message: None };
    assert!(
        decode_inbound_intent("r1", &message, "nonsense", &ColdSeams)
            .unwrap_err()
            .contains("unsupported client message kind")
    );
}

#[test]
fn the_empty_resume_guard_follows_go() {
    // Not a resume: never ignored.
    assert!(!should_ignore_empty_resume(
        false, None, None, 0, "c", "r", &ColdSeams
    ));
    // Pending tool calls mean the resume continues something.
    assert!(!should_ignore_empty_resume(
        true, None, None, 2, "c", "r", &ColdSeams
    ));
    // No stored conversation: not ignored.
    assert!(!should_ignore_empty_resume(
        true, None, None, 0, "c", "r", &ColdSeams
    ));
    // Loop status decides.
    let mut conversation = cursor_backend::history::ConversationFile::default();
    assert!(
        empty_resume_can_be_ignored(&conversation),
        "no status and no request"
    );
    conversation.current_request_id = "req-1".into();
    assert!(!empty_resume_can_be_ignored(&conversation));
    conversation.current_loop_status = "completed".into();
    assert!(empty_resume_can_be_ignored(&conversation));
    conversation.current_loop_status = "idle".into();
    assert!(empty_resume_can_be_ignored(&conversation));
    conversation.current_loop_status = "running".into();
    assert!(!empty_resume_can_be_ignored(&conversation));
}

struct ActiveSeams {
    conversation: Option<cursor_backend::history::ConversationFile>,
}

impl cursor_backend::service_intent::IntentSeams for ActiveSeams {
    fn has_active_conversation(&self, _conversation_id: &str, _request_id: &str) -> bool {
        false
    }
    fn load_conversation_for_resume_guard(
        &self,
        _conversation_id: &str,
    ) -> Option<cursor_backend::history::ConversationFile> {
        self.conversation.clone()
    }
    fn resolve_model_name(&self, _message: &AgentClientMessage, model_id: &str) -> String {
        model_id.to_owned()
    }
    fn stream_snapshot(
        &self,
        _request_id: &str,
    ) -> Option<cursor_backend::service_intent::StreamSnapshot> {
        None
    }
}

#[test]
fn an_empty_resume_of_a_finished_conversation_is_ignored() {
    let seams = ActiveSeams {
        conversation: Some(cursor_backend::history::ConversationFile {
            current_loop_status: "completed".into(),
            ..Default::default()
        }),
    };
    let message = run_request("conv-1", Action::ResumeAction(ResumeAction::default()));
    let intent = decode_inbound_intent("r1", &message, "run_request", &seams).unwrap();
    assert_eq!(intent.kind, "metadata");
    assert!(!intent.starts_run);
    assert_eq!(
        intent.ignored_reason, "empty_resume_without_pending_continuation",
        "an empty resume with nothing to continue degrades to metadata"
    );
}

#[test]
fn an_empty_resume_of_a_busy_conversation_runs() {
    let seams = ActiveSeams {
        conversation: Some(cursor_backend::history::ConversationFile {
            current_loop_status: "running".into(),
            ..Default::default()
        }),
    };
    let message = run_request("conv-1", Action::ResumeAction(ResumeAction::default()));
    let intent = decode_inbound_intent("r1", &message, "run_request", &seams).unwrap();
    assert_eq!(intent.kind, "run");
    assert!(intent.starts_run);
}
