//! Replays recorded `apperror.Classify` runs and compares them with Go.

use std::time::Duration;

use cursor_backend::app_error::{Cause, Options, classify};
use serde_json::Value;

fn code(value: &str) -> Option<&'static str> {
    Some(match value {
        "configuration_invalid" => "configuration_invalid",
        _ => return None,
    })
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/app_error.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let kind = row["kind"].as_str().unwrap();
        let status = row["status"].as_i64().unwrap();
        let cause = Cause {
            text: row["text"].as_str().unwrap().to_string(),
            canceled: kind == "canceled",
            deadline_exceeded: kind == "deadline",
            net_timeout: (kind == "net").then(|| row["timeout"].as_bool().unwrap()),
            status: (kind == "status").then_some(status),
            retry_after: (kind == "status")
                .then(|| Duration::from_millis(row["retry_ms"].as_u64().unwrap())),
        };
        let o = row["o"].as_i64().unwrap();
        let options = Options {
            trace_id: Some(row["trace"].as_str().unwrap().to_string()),
            code: (o & 1 != 0).then(|| code("configuration_invalid").unwrap()),
            kind: (o & 2 != 0).then_some("configuration"),
            disposition: (o & 4 != 0).then_some("blocked"),
            user_message: row["user_msg"]
                .as_bool()
                .unwrap()
                .then(|| "  custom  ".to_string()),
        };
        let got = classify("  op  ", &cause, &options);
        let res = &row["res"];
        let at = line.chars().take(300).collect::<String>();
        assert_eq!(got.operation, res["operation"].as_str().unwrap(), "{at}");
        assert_eq!(got.code, res["code"].as_str().unwrap(), "{at}");
        assert_eq!(got.kind, res["kind"].as_str().unwrap(), "{at}");
        assert_eq!(
            got.disposition,
            res["disposition"].as_str().unwrap(),
            "{at}"
        );
        assert_eq!(
            got.retry_after.as_millis() as i64,
            res["retry_after_ms"].as_i64().unwrap(),
            "{at}"
        );
        assert_eq!(
            got.user_message,
            res["user_message"].as_str().unwrap(),
            "{at}"
        );
        assert_eq!(
            got.technical_message,
            // Go cuts at 1024 bytes even inside a character, leaving a broken
            // byte (shown as U+FFFD); here the cut stays on a boundary.
            res["technical"].as_str().unwrap().replace("\u{fffd}…", "…"),
            "{at}"
        );
        assert_eq!(got.trace_id, res["trace_id"].as_str().unwrap(), "{at}");
        assert_eq!(got.status, res["status"].as_i64().unwrap(), "{at}");
        let error = res["error"].as_str().unwrap().replace("\u{fffd}…", "…");
        assert_eq!(got.message(), error, "{at}");
        rows += 1;
    }
    assert_eq!(rows, 240);
}
