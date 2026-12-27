//! An UpdateCurrentStep call, against what Go made of it.

use cursor_backend::communicate_update::{decode_args, error_payload, state_key, success_payload};
use serde_json::Value;

#[test]
fn calls_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/communicate_update.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let text = |key: &str| row[key].as_str().unwrap().to_owned();
        if row.get("args").is_some() {
            match (decode_args(&text("args")), row["kind"].as_str().unwrap()) {
                (Ok(args), "success") => {
                    assert_eq!(args.current_step, text("step"), "{row}");
                    assert_eq!(
                        args.final_summary.is_some(),
                        row["has_summary"] == true,
                        "{row}"
                    );
                    assert_eq!(
                        args.final_summary.unwrap_or_default(),
                        text("summary"),
                        "{row}"
                    );
                    assert_eq!(
                        args.completed_subtitle.is_some(),
                        row["has_subtitle"] == true,
                        "{row}"
                    );
                    assert_eq!(
                        args.completed_subtitle.unwrap_or_default(),
                        text("subtitle"),
                        "{row}"
                    );
                    assert_eq!(success_payload(&text("step")), text("payload"), "{row}");
                }
                (Err(message), "error") => {
                    let want = text("error");
                    // a syntax error is worded by each parser
                    let syntax = want.contains("invalid character");
                    if syntax {
                        assert!(!message.is_empty(), "{row}");
                    } else {
                        assert_eq!(message, want, "{row}");
                    }
                    assert_eq!(error_payload(&want), text("payload"), "{row}");
                }
                (got, _) => panic!("{got:?}: {row}"),
            }
        } else if row.get("msg").is_some() {
            assert_eq!(error_payload(&text("msg")), text("payload"), "{row}");
        } else if row.get("key_in").is_some() {
            assert_eq!(state_key(&text("key_in")), text("key"), "{row}");
        } else {
            assert_eq!(success_payload(&text("step_in")), text("payload"), "{row}");
        }
    }
    assert_eq!(rows, 35);
}
