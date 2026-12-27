//! A GenerateImage call, against what Go made of it.

use cursor_backend::generate_image::{Outcome, error_payload, prepare};
use serde_json::Value;

#[test]
fn calls_match_go() {
    let mut rows = 0;
    for line in include_str!("golden/generate_image.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("args").is_none() {
            assert_eq!(
                error_payload(row["msg"].as_str().unwrap()),
                row["payload"].as_str().unwrap(),
                "{row}"
            );
            continue;
        }
        let got = prepare(row["args"].as_str().unwrap());
        assert_eq!(got.history_args, row["history"].as_str().unwrap(), "{row}");
        let want = row["payload"].as_str().unwrap();
        match (&got.outcome, row["kind"].as_str().unwrap()) {
            (
                Outcome::Success {
                    file_path,
                    image_data,
                    payload,
                },
                "success",
            ) => {
                assert_eq!(payload, want, "{row}");
                assert_eq!(file_path, row["file_path"].as_str().unwrap(), "{row}");
                assert_eq!(image_data, row["image_data"].as_str().unwrap(), "{row}");
            }
            // a syntax error is worded by each parser; the rest must match
            (Outcome::Error(message), "error")
                if want.starts_with("decode GenerateImage args failed: ")
                    && !want.contains("json: cannot unmarshal")
                    && want != "decode GenerateImage args failed: unexpected end of JSON input" =>
            {
                assert!(
                    message.starts_with("decode GenerateImage args failed: "),
                    "{row}"
                );
            }
            (Outcome::Error(message), "error") => assert_eq!(message, want, "{row}"),
            (got, _) => panic!("{got:?}: {row}"),
        }
    }
    assert_eq!(rows, 75);
}
