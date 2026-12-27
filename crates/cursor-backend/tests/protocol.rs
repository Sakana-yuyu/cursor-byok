//! Replays what Go decodes from appends and does with its run queue.

use cursor_backend::protocol::{
    DecodeError, append_debug_data, append_request_id, decode_append, message_kind,
};
use cursor_backend::run_queue::{Admission, Intent, RunQueue};
use cursor_proto::aiserver::v1::{BidiAppendRequest, BidiRequestId};
use serde_json::{Value, json};

fn rows(golden: &str) -> impl Iterator<Item = Value> + '_ {
    golden
        .lines()
        .map(|line| serde_json::from_str(line).expect("golden row"))
}

#[test]
fn appends_decode_as_in_go() {
    let mut failures = Vec::new();
    // Go skips a known field sent with the wrong wire type; prost rejects the
    // whole message. Only damaged bytes look like that.
    let mut stricter = 0;
    for row in rows(include_str!("golden/protocol.jsonl")) {
        let data = row["data"].as_str().unwrap();
        let binary = hex::decode(row["binary"].as_str().unwrap()).unwrap();
        let mut actual = json!({
            "data": data,
            "binary": row["binary"],
            "debug": append_debug_data(data, &binary),
            "hex": "",
            "kind": "",
        });
        match decode_append(data, &binary) {
            Ok(appended) => {
                actual["hex"] = appended.payload_hex.into();
                if let Some(message) = appended.message {
                    actual["kind"] = message_kind(&message).into();
                    actual["message"] = cursor_proto::to_json(&message).unwrap();
                }
            }
            Err(DecodeError::Message {
                reason,
                payload_hex,
            }) => {
                if row["error"].is_null() && reason.to_string().contains("invalid wire type") {
                    assert_eq!(row["hex"], payload_hex.as_str());
                    stricter += 1;
                    continue;
                }
                actual["hex"] = payload_hex.into();
                actual["error"] = "decode agent client message failed".into();
            }
            Err(error) => actual["error"] = error.to_string().into(),
        }
        if actual != row {
            failures.push(format!("go:   {row}\nrust: {actual}"));
        }
    }
    assert_eq!(stricter, 4);
    assert!(
        failures.is_empty(),
        "{} differ, first:\n{}",
        failures.len(),
        failures[..failures.len().min(5)].join("\n")
    );
}

#[derive(Clone)]
struct Run(Value);

impl Intent for Run {
    fn conversation_id(&self) -> &str {
        self.0["c"].as_str().unwrap()
    }

    fn request_id(&self) -> &str {
        self.0["r"].as_str().unwrap()
    }
}

#[test]
fn the_queue_behaves_as_in_go() {
    for (scenario, steps) in rows(include_str!("golden/run_queue.jsonl")).enumerate() {
        let queue = RunQueue::new();
        for (number, step) in steps.as_array().unwrap().iter().enumerate() {
            let intent = Run(step["intent"].clone());
            let (conversation, request) = (intent.conversation_id(), intent.request_id());
            let op = step["op"].as_str().unwrap();
            let mut actual = json!({"op": op, "intent": intent.0});
            match op {
                "submit" => {
                    let mut seen = None;
                    let admission = queue.submit_checked(&intent, |existing, incoming| {
                        seen = Some(existing.0.clone());
                        (existing.0["t"] == incoming.0["t"]).then_some(()).ok_or(())
                    });
                    let (result, owner, position) = match admission {
                        Ok(Admission::Start) => ("start", String::new(), 0),
                        Ok(Admission::Queued { owner, position }) => ("queued", owner, position),
                        Ok(Admission::Duplicate { owner }) => ("duplicate", owner, 0),
                        Err(()) => ("rejected", String::new(), 0),
                    };
                    actual["result"] = result.into();
                    actual["owner"] = owner.into();
                    actual["position"] = position.into();
                    actual["existing"] = seen.into();
                }
                "finish" => {
                    if let Some(next) = queue.finish(conversation, request) {
                        actual["next"] = next.0;
                    }
                }
                "cancel" => {
                    if let Some(canceled) = queue.cancel_queued(conversation, request) {
                        actual["canceled"] = canceled.intent.0;
                        actual["position"] = canceled.position.into();
                    }
                }
                "cancel_any" => {
                    if let Some((found, canceled)) = queue.cancel_queued_by_request_id(request) {
                        actual["conversation"] = found.into();
                        actual["canceled"] = canceled.intent.0;
                        actual["position"] = canceled.position.into();
                    }
                }
                _ => queue.close(),
            }
            actual["is_owner"] = queue.is_owner(conversation, request).into();
            actual["now_owner"] = queue.owner(conversation).into();
            actual["len"] = queue.pending(conversation).into();
            assert_eq!(&actual, step, "scenario {scenario}, step {number}");
        }
    }
}

#[test]
fn request_ids_lose_surrounding_space() {
    let mut request = BidiAppendRequest::default();
    assert_eq!(append_request_id(&request), "");
    request.request_id = Some(BidiRequestId {
        request_id: "\u{3000} id-1\r\n".into(),
    });
    assert_eq!(append_request_id(&request), "id-1");
}
