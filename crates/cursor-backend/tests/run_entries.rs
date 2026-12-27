//! The first entries of a run, in the order Go writes them.

use cursor_backend::run_entries::{
    RunInput, build_run_entries, build_selected_cursor_commands_prompt_section, escape_prompt_xml,
};
use cursor_proto::agent::v1::{
    AgentMode, RequestContext, SelectedContext, SelectedCursorCommand, UserMessage,
};

fn input<'a>(
    user_message: Option<&'a UserMessage>,
    request_context: Option<&'a RequestContext>,
) -> RunInput<'a> {
    RunInput {
        request_id: "req-1",
        user_message,
        request_context,
        mode: AgentMode::Agent,
        has_explicit_mode: false,
        mode_source: "",
        model_id: "model-x",
        model_name: "Model X",
        prewarm: false,
    }
}

fn kinds(entries: &[cursor_backend::history::HistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.kind.as_str()).collect()
}

#[test]
fn the_entry_order_matches_go() {
    let user_message = UserMessage {
        text: "hello".into(),
        ..Default::default()
    };
    let request_context = RequestContext {
        user_intent_summary: Some("summary".into()),
        ..Default::default()
    };
    let entries = build_run_entries(&input(Some(&user_message), Some(&request_context)), 1)
        .expect("entries build");
    assert_eq!(
        kinds(&entries),
        vec!["request_context", "user_message", "metadata", "metadata"],
        "context, message, mode, run request — in that order"
    );
    assert_eq!(entries[0].role, "user");
    assert_eq!(entries[1].role, "user");
    assert_eq!(entries[2].role, "system");
}

#[test]
fn the_request_context_payload_is_protojson() {
    let request_context = RequestContext {
        user_intent_summary: Some("summary".into()),
        ..Default::default()
    };
    let entries = build_run_entries(&input(None, Some(&request_context)), 1).unwrap();
    let payload = entries[0].payload.as_ref().unwrap().get();
    let parsed: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(
        parsed["userIntentSummary"], "summary",
        "protojson uses camelCase names"
    );
}

#[test]
fn turn_two_keeps_only_the_realtime_context() {
    let request_context = RequestContext {
        rules: vec![cursor_proto::agent::v1::CursorRule {
            full_path: "style.mdc".into(),
            content: "rule body".into(),
            ..Default::default()
        }],
        env: Some(cursor_proto::agent::v1::RequestContextEnv {
            agent_transcripts_folder: "/transcripts".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let first = build_run_entries(&input(None, Some(&request_context)), 1).unwrap();
    let second = build_run_entries(&input(None, Some(&request_context)), 2).unwrap();
    assert_eq!(
        first[0].kind, "request_context",
        "turn one persists the static half"
    );
    assert_eq!(
        second[0].kind, "request_context",
        "non-skill rules are realtime content, so turn two still writes a context entry"
    );
    let payload: serde_json::Value =
        serde_json::from_str(second[0].payload.as_ref().unwrap().get()).unwrap();
    assert!(
        payload.get("env").is_none(),
        "the realtime half drops static fields like env: {payload}"
    );
    assert_eq!(
        payload["rules"][0]["fullPath"], "style.mdc",
        "the rule itself survives"
    );
    let empty = build_run_entries(&input(None, Some(&RequestContext::default())), 2).unwrap();
    assert_eq!(
        kinds(&empty),
        vec!["metadata", "metadata"],
        "an empty context writes no context entry at all"
    );
}

#[test]
fn cursor_commands_replay_follows_the_user_message() {
    let user_message = UserMessage {
        text: "run this".into(),
        selected_context: Some(SelectedContext {
            cursor_commands: vec![
                SelectedCursorCommand {
                    name: "build".into(),
                    content: "cargo build".into(),
                    ..Default::default()
                },
                SelectedCursorCommand {
                    name: "".into(),
                    content: "nameless".into(),
                    ..Default::default()
                },
                SelectedCursorCommand {
                    name: "empty".into(),
                    content: "  ".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let entries = build_run_entries(&input(Some(&user_message), None), 1).unwrap();
    assert_eq!(
        kinds(&entries),
        vec!["user_message", "prompt_context", "metadata", "metadata"]
    );
    let payload = entries[1].payload.as_ref().unwrap().get();
    let parsed: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(parsed["source"], "selected_cursor_commands");
    let content = parsed["content"].as_str().unwrap();
    assert!(
        content.contains("<cursor_command name=\"build\">\ncargo build\n</cursor_command>"),
        "named commands carry their name: {content}"
    );
    assert!(
        content.contains("<cursor_command>\nnameless\n</cursor_command>"),
        "nameless commands have no attribute: {content}"
    );
    assert!(!content.contains("empty"), "contentless commands drop");
    assert!(content.starts_with("<cursor_commands>\n"));
    assert!(content.ends_with("\n</cursor_commands>"));
}

#[test]
fn explicit_mode_adds_the_mode_change_note() {
    let user_message = UserMessage {
        text: "hi".into(),
        ..Default::default()
    };
    let mut plan = input(Some(&user_message), None);
    plan.has_explicit_mode = true;
    plan.mode_source = "client";
    plan.mode = AgentMode::Plan;
    let entries = build_run_entries(&plan, 3).unwrap();
    assert_eq!(
        kinds(&entries),
        vec!["user_message", "metadata", "metadata", "prompt_context"],
        "the mode-change note closes the batch"
    );
    let mode_payload: serde_json::Value =
        serde_json::from_str(entries[1].payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(mode_payload["value"]["mode"], "plan");
    assert_eq!(mode_payload["value"]["explicit"], true);
    assert_eq!(mode_payload["value"]["source"], "client");
    let note: serde_json::Value =
        serde_json::from_str(entries[3].payload.as_ref().unwrap().get()).unwrap();
    assert!(
        note["content"]
            .as_str()
            .unwrap()
            .contains("the active mode changed to plan"),
        "the note names the new mode"
    );
}

#[test]
fn run_request_metadata_carries_the_model() {
    let entries = build_run_entries(&input(None, None), 1).unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(entries[1].payload.as_ref().unwrap().get()).unwrap();
    assert_eq!(payload["type"], "run_request");
    assert_eq!(payload["value"]["model_id"], "model-x");
    assert_eq!(payload["value"]["model_name"], "Model X");
    assert_eq!(payload["value"]["prewarm"], false);
}

#[test]
fn command_names_escape_xml() {
    assert_eq!(
        escape_prompt_xml(r#"a<b>&"c""#),
        "a&lt;b&gt;&amp;&quot;c&quot;"
    );
    let section = build_selected_cursor_commands_prompt_section(Some(&SelectedContext {
        cursor_commands: vec![SelectedCursorCommand {
            name: "x<y".into(),
            content: "c".into(),
            ..Default::default()
        }],
        ..Default::default()
    }));
    assert!(section.contains("name=\"x&lt;y\""));
}
