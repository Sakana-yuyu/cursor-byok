use base64::Engine as _;
use cursor_backend::bridge::{Bridge, OpenContext, PendingExec, ToolInvocation, results};
use cursor_proto::agent::v1::agent_server_message::Message;
use cursor_proto::agent::v1::exec_client_message::Message as Answer;
use cursor_proto::agent::v1::{
    AgentServerMessage, ExecClientMessage, HookAdditionalContext, ToolCall,
};
use prost::Message as _;
use serde_json::Value;

#[test]
fn opening_a_tool_call_matches_go() {
    for (number, line) in include_str!("golden/bridge_open.jsonl").lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let call = ToolInvocation {
            call_id: "call-1".into(),
            name: case["name"].as_str().unwrap().into(),
            arguments: case["arguments"].as_str().unwrap().into(),
        };
        let (mut server, pending) = match Bridge::default().open(&call) {
            Ok(opened) => opened,
            Err(error) => {
                assert!(case["error"].is_string(), "case {number}: {error}: {line}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}: {line}");
        assert_eq!(pending.kind, case["kind"], "case {number}");
        assert_eq!(
            pending.opened_at.is_some(),
            case["timed"],
            "case {number}: {line}"
        );
        let prefix = case["exec_id_prefix"].as_str().unwrap();
        assert!(pending.exec_id.starts_with(prefix), "case {number}");
        if let Some(Message::ExecServerMessage(exec)) = &mut server.message {
            exec.exec_id.clear();
        }
        let expected = base64::engine::general_purpose::STANDARD
            .decode(case["message"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            server,
            AgentServerMessage::decode(expected.as_slice()).unwrap(),
            "case {number}: {line}"
        );
    }
}

fn decoded<T: prost::Message + Default>(value: &Value) -> T {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.as_str().unwrap())
        .unwrap();
    T::decode(bytes.as_slice()).unwrap()
}

fn replay_results(recorded: &str) {
    for (number, line) in recorded.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let pending = PendingExec {
            message_id: 1,
            exec_id: "exec-1".into(),
            tool_call_id: case["callId"].as_str().unwrap_or("call-1").into(),
            arguments: case["arguments"].as_str().unwrap().into(),
            kind: [
                "read",
                "write",
                "delete",
                "diagnostics",
                "canvas_diagnostics",
                "fetch",
                "record_screen",
                "write_shell_stdin",
                "force_background_shell",
                "glob",
                "grep",
                "ls",
                "mcp",
                "list_mcp_resources",
                "read_mcp_resource",
                "mcp_state",
                "shell",
                "conversation_search",
                "subagent",
                "subagent_await",
                "force_background_subagent",
                "git_diff",
                "computer_use",
                "execute_hook",
                "execute_hook_pre_compact",
            ]
            .into_iter()
            .find(|kind| case["kind"] == *kind)
            .unwrap(),
            opened_at: None,
            stdout: case["stdout"].as_str().unwrap_or_default().into(),
            stderr: case["stderr"].as_str().unwrap_or_default().into(),
            ..PendingExec::default()
        };
        let applied = if case["control"] == true {
            results::control(&decoded(&case["message"]), &pending)
        } else {
            results::apply(&decoded::<ExecClientMessage>(&case["message"]), &pending)
        };
        let applied = match applied {
            Ok(applied) => applied,
            Err(error) => {
                assert_eq!(case["error"], error.to_string(), "case {number}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}");
        assert_eq!(
            applied.payload, case["payload"],
            "case {number}: {line:.300}"
        );
        let expected: Option<ToolCall> = case["call"].is_string().then(|| decoded(&case["call"]));
        assert_eq!(applied.call, expected, "case {number}: {line:.300}");
        let hook = case["hook"].is_string().then(|| decoded(&case["hook"]));
        assert_eq!(applied.hook_response, hook, "case {number}: {line:.300}");
        if case["kind"] == "subagent_await" {
            let message: ExecClientMessage = decoded(&case["message"]);
            let outcome = match message.message {
                Some(Answer::SubagentAwaitResult(result)) => results::await_outcome(&result),
                _ => None,
            };
            let expected = case["outcome"]
                .is_string()
                .then(|| decoded(&case["outcome"]));
            assert_eq!(outcome, expected, "case {number}: {line:.300}");
        }
        assert_eq!(
            case["terminal"], applied.terminal,
            "case {number}: {line:.300}"
        );
        let delta = case["delta"].is_string().then(|| decoded(&case["delta"]));
        assert_eq!(applied.output_delta, delta, "case {number}: {line:.300}");
        let hooks: Vec<HookAdditionalContext> = case["hooks"]
            .as_array()
            .into_iter()
            .flatten()
            .map(decoded)
            .collect();
        assert_eq!(applied.hook_contexts, hooks, "case {number}: {line:.300}");
    }
}

#[test]
fn tool_results_match_go() {
    replay_results(include_str!("golden/bridge_results.jsonl"));
}

#[test]
fn search_results_match_go() {
    replay_results(include_str!("golden/bridge_search_results.jsonl"));
}

#[test]
fn mcp_results_match_go() {
    replay_results(include_str!("golden/bridge_mcp_results.jsonl"));
}

#[test]
fn shell_results_match_go() {
    replay_results(include_str!("golden/bridge_shell_results.jsonl"));
}

#[test]
fn agent_results_match_go() {
    replay_results(include_str!("golden/bridge_agent_results.jsonl"));
}

fn replay_openings(recorded: &str) {
    for (number, line) in recorded.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let text = |key: &str| case[key].as_str().unwrap().to_string();
        let list = |key: &str| case[key].as_array().unwrap().iter();
        let context = OpenContext {
            conversation_id: text("conversation"),
            root_conversation_id: text("root"),
            model_id: text("model"),
            workspace: text("workspace"),
            direct_meta_parent_child: case["direct"].as_bool().unwrap(),
            model_overrides: case["overrides"].clone(),
            selected_models: list("selected").map(decoded).collect(),
            selected_model_details: list("details").map(decoded).collect(),
        };
        let call = ToolInvocation {
            call_id: "call-1".into(),
            name: text("name"),
            arguments: text("arguments"),
        };
        let (mut server, pending) = match Bridge::default().open_in(&context, &call) {
            Ok(opened) => opened,
            Err(error) => {
                assert!(case["error"].is_string(), "case {number}: {error}: {line}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}: {line}");
        assert_eq!(pending.kind, case["kind"], "case {number}");
        assert_eq!(pending.opened_at.is_some(), case["timed"], "case {number}");
        assert!(
            pending
                .exec_id
                .starts_with(case["prefix"].as_str().unwrap()),
            "case {number}: {}",
            pending.exec_id
        );
        if let Some(Message::ExecServerMessage(exec)) = &mut server.message {
            exec.exec_id.clear();
        }
        let expected: AgentServerMessage = decoded(&case["message"]);
        assert_eq!(server, expected, "case {number}: {line}");
    }
}

#[test]
fn starting_a_subagent_matches_go() {
    replay_openings(include_str!("golden/bridge_task_open.jsonl"));
}

#[test]
fn opening_a_diff_or_computer_call_matches_go() {
    replay_openings(include_str!("golden/bridge_external_open.jsonl"));
}

#[test]
fn external_results_match_go() {
    replay_results(include_str!("golden/bridge_external_results.jsonl"));
}

#[test]
fn asking_for_a_hook_matches_go() {
    for line in include_str!("golden/bridge_hook_open.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let kind = ["execute_hook", "execute_hook_pre_compact"]
            .into_iter()
            .find(|kind| case["kind"] == *kind)
            .unwrap();
        let (mut server, pending) = Bridge::default().open_hook(decoded(&case["request"]), kind);
        assert_eq!(pending.kind, kind);
        assert_eq!(pending.opened_at.is_some(), case["timed"]);
        assert!(
            pending
                .exec_id
                .starts_with(case["prefix"].as_str().unwrap())
        );
        if let Some(Message::ExecServerMessage(exec)) = &mut server.message {
            exec.exec_id.clear();
        }
        let expected: AgentServerMessage = decoded(&case["message"]);
        assert_eq!(server, expected);
    }
}
