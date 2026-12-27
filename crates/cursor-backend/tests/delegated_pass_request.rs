//! What a worker's model call is labelled with (Go `runProviderPass`).

use cursor_backend::delegated_pass::{
    compile_summary, first_event_error, model_call_id, pass_knobs, usage_status,
};
use serde_json::{Map, json};

#[test]
fn a_call_is_named_after_its_task_and_pass() {
    assert_eq!(model_call_id("t1", 3), "t1-model-3");
    assert_eq!(
        compile_summary("compiled x", 2),
        "compiled x delegated_pass=2"
    );
    assert_eq!(usage_status(false), "completed");
    assert_eq!(usage_status(true), "provider_error");
}

#[test]
fn the_pass_is_noted_in_the_request() {
    let mut knobs = Map::new();
    knobs.insert("kept".into(), json!(1));
    pass_knobs(&mut knobs, "t1", 4, 0.8);
    assert_eq!(
        serde_json::Value::Object(knobs),
        json!({"kept": 1, "delegated_task_id": "t1", "delegated_provider_pass": 4, "delegated_context_window_ratio": 0.8})
    );
}

#[test]
fn only_silence_that_ran_out_the_wait_is_called_so() {
    let silent = "context canceled";
    assert_eq!(
        first_event_error(silent, false, true, false),
        "delegated provider produced no event within 1m30s: context canceled"
    );
    assert_eq!(first_event_error(silent, true, true, false), silent);
    assert_eq!(first_event_error(silent, false, false, false), silent);
    assert_eq!(first_event_error(silent, false, true, true), silent);
}
