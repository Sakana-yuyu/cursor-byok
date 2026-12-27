use cursor_proto::{DESCRIPTORS, aiserver::v1::AvailableModelsResponse, from_json, to_json};
use prost::{Message, Name};
use serde_json::json;

#[test]
fn protojson_and_binary_round_trip() {
    let source = json!({"modelNames": ["gpt-test", "claude-test"]});
    let message: AvailableModelsResponse = from_json(source.clone()).expect("decode json");
    let decoded = AvailableModelsResponse::decode(message.encode_to_vec().as_slice()).unwrap();

    assert_eq!(decoded, message);
    assert_eq!(to_json(&decoded).unwrap(), source);
}

#[test]
fn renamed_types_keep_their_protocol_names() {
    use cursor_proto::aiserver::v1::{McpResult, McpResultUpper};

    assert_eq!(McpResultUpper::full_name(), "aiserver.v1.MCPResult");
    assert_eq!(McpResult::full_name(), "aiserver.v1.McpResult");
}

#[test]
fn service_descriptors_are_available() {
    let services: Vec<String> = DESCRIPTORS
        .services()
        .map(|s| s.full_name().to_string())
        .collect();

    assert!(
        services.iter().any(|s| s == "agent.v1.AgentService"),
        "{services:?}"
    );
}
