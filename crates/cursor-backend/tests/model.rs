//! Parity with the Go model adapters, replayed from recorded behaviour.

use cursor_backend::model::compatibility::classify;
use cursor_backend::model::tool_call_id::{namespace_tool_call_id, provider_tool_call_id};
use cursor_backend::model::tool_schema::{SchemaPolicy, normalize};
use cursor_backend::model::xml_tool_calls::{ScanEvent, XmlToolCallScanner};
use serde_json::{Value, json};

fn cases(text: &str) -> impl Iterator<Item = Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("case parses"))
}

fn text<'a>(case: &'a Value, key: &str) -> &'a str {
    case[key].as_str().unwrap_or_default()
}

#[test]
fn tool_schemas_match_go() {
    for case in cases(include_str!("golden/model_tool_schema.jsonl")) {
        let mut policy = match text(&case, "kind") {
            "gemini" => SchemaPolicy::gemini(),
            kind => SchemaPolicy::for_kind(kind),
        };
        policy.strict = case["strict"].as_bool().unwrap_or_default();
        let mut schema: Value = serde_json::from_str(text(&case, "input")).unwrap();
        normalize(policy, &mut schema);
        let expected: Value = serde_json::from_str(text(&case, "output")).unwrap();
        assert_eq!(numbers(&schema), numbers(&expected), "{case}");
    }
}

/// Go re-encodes `1.0` as `1`; compare numbers by value.
fn numbers(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(items) => items.iter().map(numbers).collect(),
        Value::Object(object) => object
            .iter()
            .map(|(key, value)| (key.clone(), numbers(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

#[test]
fn compatibility_matches_go() {
    for case in cases(include_str!("golden/model_compatibility.jsonl")) {
        let policy = classify(
            text(&case, "base"),
            text(&case, "model"),
            text(&case, "explicit"),
        );
        let actual = json!([
            policy.kind,
            policy.prompt_cache_key,
            policy.thinking_disable_kind,
            policy.strip_private_fields,
            policy.filter_responses_tools,
            policy.drop_responses_fields,
            policy.drop_grok_sampling,
            policy.allow_responses_eof_fallback,
            policy.max_tokens_field,
        ]);
        assert_eq!(actual, case["policy"], "{case}");
    }
}

#[test]
fn tool_call_ids_match_go() {
    for case in cases(include_str!("golden/model_tool_call_id.jsonl")) {
        let raw = text(&case, "raw");
        assert_eq!(
            namespace_tool_call_id(text(&case, "model"), raw),
            text(&case, "namespaced"),
            "{case}"
        );
        assert_eq!(
            provider_tool_call_id(raw),
            text(&case, "provider"),
            "{case}"
        );
    }
}

/// Runs a whole stream and joins neighbouring text.
fn scan(chunks: &[&str]) -> Value {
    let mut scanner =
        XmlToolCallScanner::new("model-call-1", ["Read".to_string(), "Shell".to_string()]);
    let mut events: Vec<ScanEvent> = chunks.iter().flat_map(|c| scanner.feed(c)).collect();
    events.extend(scanner.finish());
    let mut output = Vec::<Value>::new();
    for event in events {
        match event {
            ScanEvent::Text(more) => match output.last_mut() {
                Some(last) if last["id"] == "" => {
                    let joined = format!("{}{more}", text(last, "text"));
                    last["text"] = joined.into();
                }
                _ => output.push(json!({ "id": "", "text": more })),
            },
            ScanEvent::Call {
                call_id,
                name,
                arguments,
            } => output.push(json!({ "id": call_id, "name": name, "arguments": arguments })),
        }
    }
    output.into()
}

#[test]
fn xml_tool_calls_match_go() {
    for case in cases(include_str!("golden/model_xml_tool_calls.jsonl")) {
        assert_eq!(scan(&[text(&case, "input")]), case["events"], "{case}");
    }
}

/// The Go scanner loses, mangles or panics on these; the port must not.
#[test]
fn xml_tool_calls_survive_any_split() {
    let call = r#"<tool_call>{"name":"Read","arguments":{"path":"/中"}}</tool_call>"#;
    let result = r#"<tool_result name="Read">made up</tool_result>"#;
    let stream = format!("Let me read that for you, one moment. <{call}{result} done <tool");
    let expected = scan(&[&stream]);
    assert_eq!(
        expected[0]["text"],
        "Let me read that for you, one moment. <"
    );
    assert_eq!(expected[1]["name"], "Read");
    assert_eq!(expected[1]["arguments"], r#"{"path":"/中"}"#);
    assert_eq!(expected[2]["text"], " done <tool");
    assert_eq!(expected.as_array().unwrap().len(), 3);

    let boundaries: Vec<usize> = (1..stream.len())
        .filter(|&at| stream.is_char_boundary(at))
        .collect();
    for &first in &boundaries {
        assert_eq!(
            scan(&[&stream[..first], &stream[first..]]),
            expected,
            "split at {first}"
        );
    }
    let characters: Vec<String> = stream.chars().map(String::from).collect();
    let characters: Vec<&str> = characters.iter().map(String::as_str).collect();
    assert_eq!(scan(&characters), expected);
}

#[test]
fn gemini_matches_go() {
    use cursor_backend::model::gemini::{StreamParser, endpoint_url, prepare};
    use cursor_backend::model::types::{ModelEvent, StreamError, StreamRequest};

    for (number, case) in cases(include_str!("golden/model_gemini.jsonl")).enumerate() {
        let request: StreamRequest = serde_json::from_value(case["request"].clone()).unwrap();
        let base = request.base_url.trim_end_matches('/');
        assert_eq!(endpoint_url(base, &request.model_id), text(&case, "url"));
        let prepared = match prepare(&request, "") {
            Ok(prepared) => prepared,
            Err(error) => {
                assert_eq!(case["error"], true, "case {number}: {error}");
                continue;
            }
        };
        assert_eq!(prepared.body, text(&case, "body"), "case {number}");

        let mut parser = StreamParser::new(&request.model_call_id, prepared.admission);
        let mut events = Vec::new();
        let mut failure = None;
        for line in case["lines"].as_array().into_iter().flatten() {
            match parser.push_line(line.as_str().unwrap()) {
                Ok(more) => events.extend(more),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if failure.is_none() {
            match parser.finish() {
                Ok(more) => events.extend(more),
                Err(error) => failure = Some(error),
            }
        }
        let events: Vec<Value> = events
            .into_iter()
            .map(|event| match event {
                ModelEvent::TextDelta(more) => json!(["text", more]),
                ModelEvent::ThinkingDelta(more) => json!(["thinking", more]),
                ModelEvent::ThinkingCompleted { .. } => json!(["thinking_done"]),
                ModelEvent::ToolCall {
                    call_id,
                    provider_call_id,
                    name,
                    arguments,
                    ..
                } => json!(["call", call_id, provider_call_id, name, arguments]),
                ModelEvent::TurnFinished {
                    finish_reason,
                    usage,
                } => json!([
                    "finished",
                    finish_reason,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.reasoning_tokens,
                    usage.cache_read_tokens,
                    usage.present,
                    usage.cache_read_present,
                ]),
            })
            .collect();
        // Within one chunk Go reports tool calls before that chunk's text, as
        // the port does, so the order is comparable.
        let expected = case["events"].as_array().unwrap();
        if failure.is_none() {
            assert_eq!(&events, expected, "case {number}: {case}");
        } else {
            // A rejected line yields nothing here, while Go had already sent the
            // calls ahead of the bad one. The turn fails either way.
            assert!(expected.starts_with(&events), "case {number}: {case}");
        }
        let recorded = text(&case, "stream_error");
        match failure {
            None => assert_eq!(recorded, "", "case {number}"),
            Some(StreamError::EndedWithoutOutput) => assert!(recorded.contains("no output")),
            Some(StreamError::Interrupted) => assert!(recorded.contains("truncated"), "{recorded}"),
            Some(StreamError::Provider(message)) => assert_eq!(message, recorded),
            Some(StreamError::ToolAdmission(_)) => assert!(recorded.contains("admission")),
            Some(StreamError::Decode(_)) => assert!(!recorded.is_empty(), "case {number}"),
            Some(StreamError::InterruptedByProvider(message)) => panic!("{message}"),
        }
    }
}

#[test]
fn anthropic_matches_go() {
    use cursor_backend::model::anthropic::{StreamParser, endpoint_url, prepare};
    use cursor_backend::model::types::{ModelEvent, StreamError, StreamRequest};

    for (number, case) in cases(include_str!("golden/model_anthropic.jsonl")).enumerate() {
        let request: StreamRequest = serde_json::from_value(case["request"].clone()).unwrap();
        let prepared = match prepare(&request) {
            Ok(prepared) => prepared,
            Err(error) => {
                assert!(case["error"].is_string(), "case {number}: {error}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}");
        let base = request.base_url.trim_end_matches('/');
        if let Some(url) = case["url"].as_str() {
            assert_eq!(endpoint_url(base), url, "case {number}");
        }
        assert_eq!(prepared.body, text(&case, "body"), "case {number}");

        let mut parser = StreamParser::new(&request.model_call_id, prepared.admission);
        let mut events = Vec::new();
        let mut failure = None;
        for line in case["lines"].as_array().into_iter().flatten() {
            match parser.push_line(line.as_str().unwrap()) {
                Ok(more) => events.extend(more),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if failure.is_none() {
            match parser.finish() {
                Ok(more) => events.extend(more),
                Err(error) => failure = Some(error),
            }
        }
        let events: Vec<Value> = events
            .into_iter()
            .map(|event| match event {
                ModelEvent::TextDelta(more) => json!(["text", more]),
                ModelEvent::ThinkingDelta(more) => json!(["thinking", more]),
                ModelEvent::ThinkingCompleted {
                    signature, opaque, ..
                } => json!(["thinking_done", signature, opaque]),
                ModelEvent::ToolCall {
                    call_id,
                    provider_call_id,
                    name,
                    arguments,
                    ..
                } => json!(["call", call_id, provider_call_id, name, arguments]),
                ModelEvent::TurnFinished {
                    finish_reason,
                    usage,
                } => json!([
                    "finished",
                    finish_reason,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_tokens,
                    usage.cache_write_tokens,
                    usage.present,
                    usage.cache_read_present,
                    usage.cache_write_present,
                ]),
            })
            .collect();
        let recorded = text(&case, "stream_error");
        let expected = case["events"].as_array().unwrap();
        let Some(failure) = failure else {
            assert_eq!(recorded, "", "case {number}");
            assert_eq!(&events, expected, "case {number}: {case}");
            continue;
        };
        // A failing line reports only its error, so the events Go emitted
        // while handling that line are missing.
        assert!(expected.starts_with(&events), "case {number}: {case}");
        let cut_off = recorded.contains("unexpected EOF");
        let matches = match &failure {
            StreamError::EndedWithoutOutput | StreamError::Interrupted => cut_off,
            // Go's retry layer prefixes errors that follow forwarded events.
            StreamError::Provider(message) => recorded.ends_with(message.as_str()),
            StreamError::InterruptedByProvider(message) => recorded.contains(message),
            StreamError::ToolAdmission(_) => recorded.contains("admission"),
            StreamError::Decode(_) => recorded.contains("tool input"),
        };
        assert!(matches, "case {number}: {failure} / {recorded}");
    }
}

/// Go finishes parallel calls in map order; compare them as a set.
fn sort_calls(events: &mut [Value]) {
    let mut start = 0;
    while start < events.len() {
        let mut end = start;
        while end < events.len() && events[end][0] == "call" {
            end += 1;
        }
        events[start..end].sort_by_key(Value::to_string);
        start = end + 1;
    }
}

#[test]
fn openai_chat_matches_go() {
    use cursor_backend::model::openai_chat::{StreamParser, endpoint_url, prepare};
    use cursor_backend::model::types::{ModelEvent, StreamError, StreamRequest};

    let recorded = [
        include_str!("golden/model_openai_chat.jsonl"),
        include_str!("golden/model_xml_prompt.jsonl"),
    ];
    for (number, case) in recorded.into_iter().flat_map(cases).enumerate() {
        let request: StreamRequest = serde_json::from_value(case["request"].clone()).unwrap();
        let prepared = match prepare(&request, "", None) {
            Ok(prepared) => prepared,
            Err(error) => {
                assert!(case["error"].is_string(), "case {number}: {error}: {case}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}: {case}");
        let base = request.base_url.trim_end_matches('/');
        if let Some(url) = case["url"].as_str() {
            assert_eq!(endpoint_url(base), url, "case {number}");
        }
        assert_eq!(prepared.body, text(&case, "body"), "case {number}: {case}");

        let mut parser = StreamParser::new(
            &request.model_call_id,
            prepared.admission,
            prepared.deepseek,
        );
        if let Some(tools) = prepared.xml_tools {
            parser = parser.with_xml_tools(tools);
        }
        let mut events = Vec::new();
        let mut failure = None;
        for line in case["lines"].as_array().into_iter().flatten() {
            match parser.push_line(line.as_str().unwrap()) {
                Ok(more) => events.extend(more),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if failure.is_none() {
            match parser.finish() {
                Ok(more) => events.extend(more),
                Err(error) => failure = Some(error),
            }
        }
        let mut events: Vec<Value> = events
            .into_iter()
            .map(|event| match event {
                ModelEvent::TextDelta(more) => json!(["text", more]),
                ModelEvent::ThinkingDelta(more) => json!(["thinking", more]),
                ModelEvent::ThinkingCompleted { .. } => json!(["thinking_done"]),
                ModelEvent::ToolCall {
                    call_id,
                    provider_call_id,
                    name,
                    arguments,
                    ..
                } => json!(["call", call_id, provider_call_id, name, arguments]),
                ModelEvent::TurnFinished {
                    finish_reason,
                    usage,
                } => json!([
                    "finished",
                    finish_reason,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.reasoning_tokens,
                    usage.cache_read_tokens,
                    usage.cache_write_tokens,
                    usage.present,
                    usage.cache_read_present,
                    usage.cache_write_present,
                ]),
            })
            .collect();
        let recorded = text(&case, "stream_error");
        let mut expected = case["events"].as_array().unwrap().clone();
        sort_calls(&mut events);
        sort_calls(&mut expected);
        let Some(failure) = failure else {
            assert_eq!(recorded, "", "case {number}: {case}");
            assert_eq!(events, expected, "case {number}: {case}");
            continue;
        };
        // Map order also decides which calls Go released before a bad one.
        assert!(
            events.iter().all(|event| expected.contains(event)),
            "case {number}: {case}"
        );
        let matches = match &failure {
            StreamError::Provider(message) => recorded.contains(message.as_str()),
            StreamError::ToolAdmission(_) => recorded.contains("admission"),
            StreamError::Decode(_) => !recorded.is_empty(),
            _ => false,
        };
        assert!(matches, "case {number}: {failure} / {recorded}");
    }
}

#[test]
fn openai_responses_matches_go() {
    use cursor_backend::model::openai_responses::{StreamParser, endpoint_url, prepare};
    use cursor_backend::model::types::{ModelEvent, ReasoningItem, StreamError, StreamRequest};

    for (number, case) in cases(include_str!("golden/model_openai_responses.jsonl")).enumerate() {
        let request: StreamRequest = serde_json::from_value(case["request"].clone()).unwrap();
        let prepared = match prepare(&request, "", None) {
            Ok(prepared) => prepared,
            Err(error) => {
                assert!(case["error"].is_string(), "case {number}: {error}: {case}");
                continue;
            }
        };
        assert_eq!(case["error"], Value::Null, "case {number}: {case}");
        let base = request.base_url.trim_end_matches('/');
        if let Some(url) = case["url"].as_str() {
            assert_eq!(endpoint_url(base), url, "case {number}");
        }
        // Go forwards a reasoning summary with its original key order; here the
        // keys are sorted like the rest of the body.
        let replays_summary = request.messages.iter().any(|message| {
            message
                .openai_responses_reasoning_summary
                .as_array()
                .is_some_and(|entries| !entries.is_empty())
        });
        if replays_summary {
            assert_eq!(
                serde_json::from_str::<Value>(&prepared.body).unwrap(),
                serde_json::from_str::<Value>(text(&case, "body")).unwrap(),
                "case {number}: {case}"
            );
        } else {
            assert_eq!(prepared.body, text(&case, "body"), "case {number}: {case}");
        }

        let mut parser = StreamParser::new(
            &request.model_call_id,
            prepared.admission,
            prepared.allow_eof_fallback,
        );
        let mut events = Vec::new();
        let mut failure = None;
        for line in case["lines"].as_array().into_iter().flatten() {
            match parser.push_line(line.as_str().unwrap()) {
                Ok(more) => events.extend(more),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if failure.is_none() {
            match parser.finish() {
                Ok(more) => events.extend(more),
                Err(error) => failure = Some(error),
            }
        }
        let mut events: Vec<Value> = events
            .into_iter()
            .map(|event| match event {
                ModelEvent::TextDelta(more) => json!(["text", more]),
                ModelEvent::ThinkingDelta(more) => json!(["thinking", more]),
                ModelEvent::ThinkingCompleted {
                    signature, item, ..
                } => {
                    let source = if item.is_some() {
                        "openai_responses"
                    } else {
                        ""
                    };
                    let item = item.unwrap_or(ReasoningItem {
                        id: String::new(),
                        status: String::new(),
                        summary: Value::Null,
                    });
                    json!([
                        "thinking_done",
                        signature,
                        source,
                        item.id,
                        item.status,
                        item.summary
                    ])
                }
                ModelEvent::ToolCall {
                    call_id,
                    provider_call_id,
                    name,
                    arguments,
                    item_id,
                    item_status,
                } => json!([
                    "call",
                    call_id,
                    provider_call_id,
                    name,
                    arguments,
                    item_id,
                    item_status
                ]),
                ModelEvent::TurnFinished {
                    finish_reason,
                    usage,
                } => json!([
                    "finished",
                    finish_reason,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.reasoning_tokens,
                    usage.cache_read_tokens,
                    usage.cache_write_tokens,
                    usage.present,
                    usage.cache_read_present,
                    usage.cache_write_present,
                ]),
            })
            .collect();
        let recorded = text(&case, "stream_error");
        let mut expected = case["events"].as_array().unwrap().clone();
        for event in &mut expected {
            if event[0] == "thinking_done" {
                let raw = event[5].as_str().unwrap_or_default();
                event[5] = serde_json::from_str(raw).unwrap_or(Value::Null);
            }
        }
        sort_calls(&mut events);
        sort_calls(&mut expected);
        let Some(failure) = failure else {
            assert_eq!(recorded, "", "case {number}: {case}");
            assert_eq!(events, expected, "case {number}: {case}");
            continue;
        };
        // Map order also decides which calls Go released before a bad one.
        assert!(
            events.iter().all(|event| expected.contains(event)),
            "case {number}: {case}"
        );
        let matches = match &failure {
            StreamError::Provider(message) => recorded.contains(message.as_str()),
            StreamError::ToolAdmission(_) => recorded.contains("admission"),
            StreamError::Decode(_) => !recorded.is_empty(),
            StreamError::Interrupted => recorded.contains("interrupted mid-response"),
            StreamError::InterruptedByProvider(message) => recorded.contains(message.as_str()),
            StreamError::EndedWithoutOutput => recorded.contains("truncated before terminal"),
        };
        assert!(matches, "case {number}: {failure} / {recorded}");
    }
}

#[test]
fn agent_budget_uses_the_sent_tool_schema_size() {
    use cursor_backend::model::budget::fit_request;
    use cursor_backend::model::openai_chat;
    use cursor_backend::model::types::{Message, StreamRequest};
    use cursor_backend::prompt_compile::{load_tools, system_prompt};
    use cursor_proto::agent::v1::AgentMode;

    let (tools, _) = load_tools(AgentMode::Agent, "").unwrap();
    let system = system_prompt(AgentMode::Agent, "", "本地演示模型").unwrap();
    let mut request = StreamRequest {
        model_id: "demo-fast-v1".into(),
        provider_model_id: "demo-fast-v1".into(),
        provider: "openai".into(),
        base_url: "http://127.0.0.1:53972/v1".into(),
        messages: vec![
            Message {
                role: "system".into(),
                content: system,
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: "local-ui-roundtrip".into(),
                ..Default::default()
            },
        ],
        tools,
        context_window_tokens: 32_768,
        resolved_context_window_tokens: 32_768,
        output_safety_tokens: 1024,
        max_tokens: 4096,
        ..Default::default()
    };
    let sent = openai_chat::prepare(&request, "", None).expect("最终协议请求应当在上限内");
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert!(
        body["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty())
    );
    let original_tools = request.tools.clone();
    fit_request(&mut request).expect("预检不应因工具描述缩进而拒绝已通过协议层检查的请求");
    assert_eq!(request.context_window_tokens, 32_768);
    assert_eq!(request.tools, original_tools);
    let after = openai_chat::prepare(&request, "", None).unwrap();
    let after: Value = serde_json::from_str(&after.body).unwrap();
    assert_eq!(after["tools"], body["tools"]);
}

#[test]
fn tool_budget_keeps_content_and_rejects_real_overflow() {
    use cursor_backend::model::budget::{BudgetError, fit_request};
    use cursor_backend::model::types::StreamRequest;

    let compact = r#"{"type":"function","function":{"name":"read","description":"a  b"}}"#;
    let spaces = " ".repeat(4096);
    for (tool, over) in [
        (compact.to_owned(), false),
        (compact.replacen('{', &format!("{{\n{spaces}"), 1), false),
        (compact.replace("a  b", &spaces), true),
        (format!("{{x{spaces}x}}"), true),
    ] {
        let mut request = StreamRequest {
            context_window_tokens: 1024,
            max_tokens: 128,
            tools: vec![tool.clone()],
            ..Default::default()
        };
        let result = fit_request(&mut request);
        if over {
            assert!(matches!(result, Err(BudgetError::Exceeded { .. })));
        } else {
            assert_eq!(result, Ok(()));
        }
        assert_eq!(request.tools, [tool]);
    }
}

#[test]
fn context_budget_matches_go() {
    use cursor_backend::model::budget::fit_request;
    use cursor_backend::model::types::StreamRequest;

    for (number, case) in cases(include_str!("golden/model_context_budget.jsonl")).enumerate() {
        let mut request: StreamRequest = serde_json::from_value(case["request"].clone()).unwrap();
        let error = fit_request(&mut request).err().map(|e| e.to_string());
        assert_eq!(
            error.as_deref().unwrap_or_default(),
            text(&case, "error"),
            "case {number}: {case}"
        );
        assert_eq!(
            json!([request.max_tokens, request.anthropic_max_tokens]),
            json!([case["max_tokens"], case["anthropic_max_tokens"]]),
            "case {number}: {case}"
        );
    }
}
