//! Compares the recovery texts with Go's.

use cursor_backend::hidden_edit_recovery::*;
use serde_json::Value;

fn s(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/hidden_edit_recovery.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let pending = StalledExec {
            exec_kind: s(&row["kind"]),
            exec_id: s(&row["id"]),
        };
        let (tool, path, reason) = (s(&row["tool"]), s(&row["path"]), s(&row["reason"]));
        assert_eq!(
            not_dispatched_payload(tool, path, pending, reason),
            s(&row["nd"])
        );
        assert_eq!(
            unknown_outcome_payload(tool, path, pending, reason),
            s(&row["uo"])
        );
    }
    assert_eq!(rows, 576);
}
