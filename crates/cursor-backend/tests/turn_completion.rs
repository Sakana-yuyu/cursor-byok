use cursor_backend::broker::{Broker, Opening, Phase, Status};
use cursor_backend::turn::Usage;
use cursor_backend::turn_completion::{completed_entry, finish_after_checkpoint};

#[test]
fn completed_entry_names_the_model_call() {
    let entry = completed_entry(3, " r1 ", "m9");
    assert_eq!((entry.turn_seq, entry.request_id.as_str()), (3, "r1"));
    assert_eq!(
        (entry.role.as_str(), entry.kind.as_str()),
        ("system", "metadata")
    );
    let payload: serde_json::Value = serde_json::from_str(entry.payload.unwrap().get()).unwrap();
    assert_eq!(payload["type"], "turn_completed");
    assert_eq!(payload["value"]["model_call_id"], "m9");
}

#[tokio::test]
async fn finishing_ends_the_stream_and_the_phase() {
    let broker = Broker::new();
    broker.open(Opening::new("r")).unwrap();
    let usage = Usage {
        input_tokens: 5,
        output_tokens: 6,
        ..Usage::default()
    };
    finish_after_checkpoint(&broker, "r", &usage).unwrap();
    assert_eq!(
        broker.with("r", |s| (s.status, s.phase)),
        Some((Status::Completed, Phase::Completed))
    );
    let events = broker.read("r", 0).unwrap();
    // The turn-ended message, then the end of the stream.
    assert!(events.first().unwrap().message.is_some());
    assert!(events.last().unwrap().end);
    // A stream that is gone is an error for the caller.
    assert!(finish_after_checkpoint(&broker, "gone", &usage).is_err());
}
