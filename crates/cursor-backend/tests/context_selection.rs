//! The context-window and effort selection reading, against the Go
//! parsing order and error surfaces.

use cursor_backend::context_selection::{
    custom_runtime_thinking_effort_token, extract_requested_max_mode, extract_requested_model_id,
    extract_requested_model_id_from_requested_model, extract_runtime_thinking_effort,
    extract_runtime_thinking_effort_from_requested_model, is_runtime_thinking_effort_parameter_id,
    parse_context_window_tokens, parse_requested_context_window_tokens,
    parse_runtime_model_variant_string, split_runtime_thinking_effort_variant_string,
};
use cursor_proto::agent::v1::agent_client_message::Message as ClientMessage;
use cursor_proto::agent::v1::requested_model::ModelParameterValue;
use cursor_proto::agent::v1::{AgentClientMessage, AgentRunRequest, ModelDetails, RequestedModel};

fn model(model_id: &str) -> RequestedModel {
    RequestedModel {
        model_id: model_id.into(),
        ..Default::default()
    }
}

fn parameter(id: &str, value: &str) -> ModelParameterValue {
    ModelParameterValue {
        id: id.into(),
        value: value.into(),
    }
}

#[test]
fn context_tokens_parse_as_positive_decimal_int32() {
    assert_eq!(parse_context_window_tokens("200000"), Ok(200000));
    assert_eq!(parse_context_window_tokens("1"), Ok(1));
    assert_eq!(parse_context_window_tokens("2147483647"), Ok(i32::MAX));
    assert!(parse_context_window_tokens("").is_err());
    assert!(parse_context_window_tokens("0").is_err());
    assert!(parse_context_window_tokens("-5").is_err());
    assert!(parse_context_window_tokens("1.5").is_err());
    assert!(parse_context_window_tokens("200k").is_err());
    assert!(parse_context_window_tokens("2147483648").is_err());
}

#[test]
fn variant_strings_strip_menu_attributes_from_the_right() {
    assert_eq!(
        parse_runtime_model_variant_string("gpt-5"),
        Ok(("gpt-5".to_owned(), String::new(), 0))
    );
    assert_eq!(
        parse_runtime_model_variant_string("gpt-5:context=200000"),
        Ok(("gpt-5".to_owned(), String::new(), 200000))
    );
    assert_eq!(
        parse_runtime_model_variant_string("gpt-5:fast=true:context=100000"),
        Ok(("gpt-5".to_owned(), String::new(), 100000)),
        "fast strips too and is not parsed"
    );
    // A legacy effort suffix survives the menu stripping.
    assert_eq!(
        parse_runtime_model_variant_string("gpt-5:high:context=200000"),
        Ok(("gpt-5".to_owned(), "high".to_owned(), 200000))
    );
    // Conflicting duplicate context keys are an error.
    assert!(parse_runtime_model_variant_string("gpt-5:context=100000:context=200000").is_err());
    // The same value twice merges silently.
    assert_eq!(
        parse_runtime_model_variant_string("gpt-5:context=100000:context=100000"),
        Ok(("gpt-5".to_owned(), String::new(), 100000))
    );
    // Colons inside the model id survive when the suffix cannot be an
    // effort at all (dots never match the custom-token shape).
    assert_eq!(
        parse_runtime_model_variant_string("channel:my.model"),
        Ok(("channel:my.model".to_owned(), String::new(), 0))
    );
    // But a word-shaped suffix is a trusted custom token, so this splits
    // — the Go quirk channel ids live with.
    assert_eq!(
        parse_runtime_model_variant_string("channel:model"),
        Ok(("channel".to_owned(), "model".to_owned(), 0))
    );
}

#[test]
fn effort_splitting_covers_legacy_and_custom() {
    // Legacy effort-only representation.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("high"),
        (String::new(), "high".to_owned())
    );
    // No split for a bare model id.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt-5"),
        (String::new(), String::new())
    );
    // Standard and aliased efforts split off the right end.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt-5:xhigh"),
        ("gpt-5".to_owned(), "xhigh".to_owned())
    );
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt-5:maximum"),
        ("gpt-5".to_owned(), "max".to_owned())
    );
    // A trusted custom token splits — two letters is enough.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt-5:zz"),
        ("gpt-5".to_owned(), "zz".to_owned())
    );
    // "gpt:5" never mistakes "5" for an effort.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt:5"),
        (String::new(), String::new())
    );
    // Menu attributes strip before the effort read.
    assert_eq!(
        split_runtime_thinking_effort_variant_string("gpt-5:high:context=100000"),
        ("gpt-5".to_owned(), "high".to_owned())
    );
}

#[test]
fn custom_tokens_need_two_chars_and_a_letter() {
    assert_eq!(custom_runtime_thinking_effort_token("zz"), "zz");
    assert_eq!(
        custom_runtime_thinking_effort_token("deep-think"),
        "deep-think"
    );
    assert_eq!(custom_runtime_thinking_effort_token("z"), "");
    assert_eq!(custom_runtime_thinking_effort_token("42"), "", "no letter");
    assert_eq!(
        custom_runtime_thinking_effort_token("high"),
        "",
        "standard efforts are not custom"
    );
    assert_eq!(
        custom_runtime_thinking_effort_token("Zz"),
        "zz",
        "lowercased"
    );
}

#[test]
fn parameter_ids_match_case_insensitively() {
    for id in [
        "thinking_effort",
        "EFFORT",
        "reasoning",
        "reasoning_effort",
        "thinking_intensity",
        "anthropic_thinking_effort",
        "openai_reasoning_effort",
    ] {
        assert!(is_runtime_thinking_effort_parameter_id(id), "{id}");
    }
    assert!(!is_runtime_thinking_effort_parameter_id("temperature"));
}

#[test]
fn effort_extraction_prefers_parameters_then_the_variant() {
    let mut requested = model("gpt-5:low");
    requested.is_variant_string_representation = true;
    assert_eq!(
        extract_runtime_thinking_effort_from_requested_model(Some(&requested)),
        "low"
    );
    // A parameter wins over the variant string.
    requested.parameters = vec![parameter("reasoning_effort", "high")];
    assert_eq!(
        extract_runtime_thinking_effort_from_requested_model(Some(&requested)),
        "high"
    );
    // A custom parameter value passes when it is a trusted token.
    requested.parameters = vec![parameter("effort", "deep-think")];
    assert_eq!(
        extract_runtime_thinking_effort_from_requested_model(Some(&requested)),
        "deep-think"
    );
    // Nothing at all is empty.
    let plain = model("gpt-5");
    assert_eq!(
        extract_runtime_thinking_effort_from_requested_model(Some(&plain)),
        ""
    );
}

#[test]
fn requested_context_window_merges_parameters_and_variant() {
    let mut requested = model("gpt-5:context=200000");
    requested.is_variant_string_representation = true;
    assert_eq!(
        parse_requested_context_window_tokens(Some(&requested)),
        Ok(200000)
    );
    // The same value in both places is fine.
    requested.parameters = vec![parameter("context", "200000")];
    assert_eq!(
        parse_requested_context_window_tokens(Some(&requested)),
        Ok(200000)
    );
    // Different values conflict.
    requested.parameters = vec![parameter("context", "100000")];
    assert!(parse_requested_context_window_tokens(Some(&requested)).is_err());
    // Non-context parameters do not participate.
    let mut other = model("gpt-5");
    other.parameters = vec![parameter("temperature", "1")];
    assert_eq!(parse_requested_context_window_tokens(Some(&other)), Ok(0));
}

fn run_message(model: RequestedModel) -> AgentClientMessage {
    AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            requested_model: Some(model),
            ..Default::default()
        })),
    }
}

#[test]
fn message_level_extraction_reads_run_and_prewarm() {
    let mut requested = model("gpt-5:xhigh");
    requested.is_variant_string_representation = true;
    requested.max_mode = true;
    let message = run_message(requested);
    assert_eq!(extract_runtime_thinking_effort(&message), "xhigh");
    assert!(extract_requested_max_mode(&message));
    assert_eq!(extract_requested_model_id(&message), "gpt-5");
}

#[test]
fn model_id_falls_back_to_details_then_stays_raw() {
    // A variant that fails to split keeps its raw id.
    let mut requested = model("somehash");
    requested.is_variant_string_representation = true;
    assert_eq!(
        extract_requested_model_id_from_requested_model(Some(&requested)),
        "somehash"
    );
    // Model details back up an empty requested id.
    let message = AgentClientMessage {
        message: Some(ClientMessage::RunRequest(AgentRunRequest {
            requested_model: Some(model("")),
            model_details: Some(ModelDetails {
                model_id: "details-model".into(),
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    assert_eq!(extract_requested_model_id(&message), "details-model");
}
