//! What a metadata message leads to, written out from Go's
//! `handleMetadataIntent`.

use cursor_backend::entries::TaskCompletion;
use cursor_backend::metadata_intent::{Facts, plan};
use cursor_proto::agent::v1::AgentMode;

fn kinds(plan: &cursor_backend::metadata_intent::Plan) -> Vec<String> {
    plan.entries
        .iter()
        .map(|entry| {
            let payload: serde_json::Value =
                serde_json::from_str(entry.payload.as_ref().unwrap().get()).unwrap();
            payload["type"]
                .as_str()
                .map_or_else(|| entry.kind.clone(), str::to_owned)
        })
        .collect()
}

fn base() -> Facts<'static> {
    Facts {
        kind: "metadata",
        turn_seq: 4,
        request_id: "r1",
        checkpoint_initialized: true,
        mode: AgentMode::Agent,
        ..Facts::default()
    }
}

#[test]
fn before_the_conversation_is_set_up_only_the_mode_is_noted() {
    let facts = Facts {
        checkpoint_initialized: false,
        has_explicit_mode: true,
        mode: AgentMode::Plan,
        background_shell: Some(("t", true)),
        ..base()
    };
    let planned = plan(&facts).unwrap();
    assert_eq!(planned.set_mode, Some(AgentMode::Plan));
    assert!(planned.entries.is_empty() && !planned.publish_checkpoint);
    assert!(planned.conversation_mode.is_none());

    let silent = plan(&Facts {
        has_explicit_mode: false,
        ..facts
    })
    .unwrap();
    assert_eq!(silent.set_mode, None);
}

#[test]
fn a_plain_message_is_noted_and_nothing_more() {
    let planned = plan(&base()).unwrap();
    assert_eq!(kinds(&planned), ["metadata"]);
    assert_eq!(planned.set_mode, None);
    assert!(!planned.publish_checkpoint && planned.carry_forward_model_call_id.is_none());
    let entry = &planned.entries[0];
    assert_eq!(
        entry.payload.as_ref().unwrap().get(),
        r#"{"type":"metadata","value":{"kind":"metadata","starts_run":false}}"#
    );
}

#[test]
fn backgrounding_is_recorded_only_the_first_time() {
    let completions = [Some(TaskCompletion {
        task_id: "k",
        ..TaskCompletion::default()
    })];
    let facts = Facts {
        background_shell: Some(("t1", true)),
        background_subagent: Some(("t2", true)),
        completions: &completions,
        ..base()
    };
    assert_eq!(
        kinds(&plan(&facts).unwrap()),
        [
            "metadata",
            "background_shell_action",
            "background_subagent_action",
            "background_task_completion_action"
        ]
    );
    let again = Facts {
        background_shell: Some(("t1", false)),
        background_subagent: Some(("t2", false)),
        ..facts
    };
    assert_eq!(
        kinds(&plan(&again).unwrap()),
        ["metadata", "background_task_completion_action"]
    );
    let none = Facts {
        background_shell: None,
        background_subagent: None,
        ..facts
    };
    assert_eq!(kinds(&plan(&none).unwrap()).len(), 2);
}

#[test]
fn an_explicit_mode_is_recorded_and_the_checkpoint_follows() {
    let facts = Facts {
        has_explicit_mode: true,
        mode: AgentMode::Plan,
        mode_source: "user_message",
        current_model_call_id: " m1 ",
        ..base()
    };
    let planned = plan(&facts).unwrap();
    assert_eq!(kinds(&planned), ["metadata", "mode", "prompt_context"]);
    assert_eq!(planned.set_mode, Some(AgentMode::Plan));
    assert_eq!(planned.conversation_mode, Some("plan"));
    assert_eq!(planned.carry_forward_model_call_id.as_deref(), Some("m1"));
    assert!(planned.publish_checkpoint);
    assert!(
        planned.entries[1]
            .payload
            .as_ref()
            .unwrap()
            .get()
            .contains(r#""explicit":true"#)
    );

    let no_call = plan(&Facts {
        current_model_call_id: "  ",
        ..facts
    })
    .unwrap();
    assert!(no_call.carry_forward_model_call_id.is_none());
    assert!(no_call.publish_checkpoint);
}

#[test]
fn a_mode_with_no_name_is_an_error_and_changes_nothing() {
    let facts = Facts {
        has_explicit_mode: true,
        mode: AgentMode::Triage,
        ..base()
    };
    let error = plan(&facts).unwrap_err();
    assert_eq!(error, "unsupported mode alias: AGENT_MODE_TRIAGE");
}

#[test]
fn an_unnamed_backgrounding_is_not_recorded() {
    for facts in [
        Facts {
            background_shell: Some(("", true)),
            ..base()
        },
        Facts {
            background_subagent: Some(("", true)),
            ..base()
        },
    ] {
        assert_eq!(kinds(&plan(&facts).unwrap()), ["metadata"]);
    }
}

#[test]
fn backgrounding_is_recorded_as_the_clients_and_a_run_start_is_noted() {
    let facts = Facts {
        starts_run: true,
        background_shell: Some(("t1", true)),
        background_subagent: Some(("t2", true)),
        ..base()
    };
    let planned = plan(&facts).unwrap();
    let payload = |index: usize| planned.entries[index].payload.as_ref().unwrap().get();
    assert!(payload(0).contains(r#""starts_run":true"#));
    assert!(payload(1).contains(r#""source":"client""#));
    assert!(payload(2).contains(r#""source":"client""#));
}
