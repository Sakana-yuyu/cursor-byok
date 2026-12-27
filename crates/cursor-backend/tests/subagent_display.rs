//! Replays recorded Task display scenarios and compares them with Go.

use cursor_backend::subagent_display::*;
use cursor_proto::agent::v1::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn subagent(kind: &str) -> Option<SubagentType> {
    let t = match kind {
        "nil" => return None,
        "empty" => return Some(SubagentType::default()),
        "explore" => subagent_type::Type::Explore(Default::default()),
        "browser" => subagent_type::Type::BrowserUse(Default::default()),
        "shell" => subagent_type::Type::Shell(Default::default()),
        "bash" => subagent_type::Type::Bash(Default::default()),
        "debug" => subagent_type::Type::Debug(Default::default()),
        custom => subagent_type::Type::Custom(SubagentTypeCustom {
            name: custom.strip_prefix("custom:").unwrap().to_string(),
        }),
    };
    Some(SubagentType { r#type: Some(t) })
}

#[test]
fn matches_go() {
    let (mut transient, mut display) = (0, 0);
    for line in include_str!("golden/subagent_display.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["kind"] == "transient" {
            transient += 1;
            assert_eq!(is_transient_failure(&s(&row["text"])), row["out"], "{line}");
            continue;
        }
        display += 1;
        let sub = subagent(&s(&row["sub"]));
        let name = type_name_for_display(sub.as_ref());
        assert_eq!(name, s(&row["name"]), "{line}");
        let parent = s(&row["parent"]);
        assert_eq!(
            effective_display_model(&name, &parent, &row["ovr"]),
            s(&row["eff"]),
            "{line}"
        );
        let call = match row["shape"].as_i64().unwrap() {
            1 => ToolCall {
                tool: Some(tool_call::Tool::TaskToolCall(TaskToolCall::default())),
                ..Default::default()
            },
            2 => ToolCall::default(),
            _ => ToolCall {
                tool: Some(tool_call::Tool::TaskToolCall(TaskToolCall {
                    args: Some(TaskArgs {
                        subagent_type: sub,
                        ..Default::default()
                    }),
                    ..Default::default()
                })),
                ..Default::default()
            },
        };
        let out = rewrite_task_for_display(&call, &parent, &row["ovr"]);
        let model = match &out.tool {
            Some(tool_call::Tool::TaskToolCall(task)) => {
                task.args.as_ref().and_then(|a| a.model.clone())
            }
            _ => None,
        };
        match &row["model"] {
            Value::Null => assert_eq!(model, None, "{line}"),
            want => assert_eq!(model.as_deref(), want.as_str(), "{line}"),
        }
        assert_eq!(out == call, row["same"].as_bool().unwrap(), "{line}");
    }
    assert_eq!((transient, display), (18, 1500));
}
