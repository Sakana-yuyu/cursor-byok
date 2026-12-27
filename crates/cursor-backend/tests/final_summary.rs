//! A send_final_summary call, against what Go made of it.

use cursor_backend::final_summary::{Outcome, prepare};
use serde_json::Value;

#[test]
fn calls_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/final_summary.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let got = prepare(row["args"].as_str().unwrap());
        let want = row["payload"].as_str().unwrap();
        match (&got, row["kind"].as_str().unwrap()) {
            (Outcome::Success { summary }, "success") => {
                assert_eq!(got.payload(), want, "{row}");
                assert_eq!(
                    summary.is_some(),
                    row["has_summary"].as_bool().unwrap(),
                    "{row}"
                );
                assert_eq!(
                    summary.as_deref().unwrap_or(""),
                    row["summary"].as_str().unwrap(),
                    "{row}"
                );
            }
            // a syntax error is worded by each parser
            (Outcome::Error(message), "error") if want.contains("invalid character") => {
                assert!(
                    message.starts_with("decode send_final_summary args failed: "),
                    "{row}"
                );
            }
            (Outcome::Error(message), "error") => assert_eq!(message, want, "{row}"),
            (got, _) => panic!("{got:?}: {row}"),
        }
    }
    assert_eq!(rows, 27);
}
