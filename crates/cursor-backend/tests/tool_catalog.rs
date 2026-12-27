//! Which tools a mode offers, against Go's tables.

use cursor_backend::tool_catalog::{is_allowed_in_mode, is_known_built_in};
use cursor_proto::agent::v1::AgentMode;
use serde_json::Value;

#[test]
fn tool_tables_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/modes.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let tool = row["tool"].as_str().unwrap();
        assert_eq!(is_known_built_in(tool), row["known"], "{row}");
        for (field, subagent) in [("modes", ""), ("child", " sub ")] {
            for (name, allowed) in row[field].as_object().unwrap() {
                let mode = AgentMode::from_str_name(name).unwrap();
                assert_eq!(
                    is_allowed_in_mode(mode, subagent, tool),
                    allowed.as_bool().unwrap(),
                    "{tool} in {name} ({field})"
                );
            }
        }
    }
    assert_eq!(rows, 40);
}

#[test]
fn a_blank_subagent_type_is_a_top_level_conversation() {
    assert!(is_allowed_in_mode(AgentMode::Plan, "  ", "CreatePlan"));
    assert!(!is_allowed_in_mode(AgentMode::Plan, "x", "CreatePlan"));
}
