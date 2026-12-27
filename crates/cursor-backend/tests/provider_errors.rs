//! Replays recorded provider errors and compares them with Go.

use cursor_backend::provider_errors::*;
use serde_json::{Value, json};

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

#[test]
fn matches_go() {
    let text = include_str!("golden/provider_errors.jsonl");
    let mut rows = 0;
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        if row.get("recovery").is_some() {
            let facts = HttpStatusFacts {
                status_code: row["code"].as_i64().unwrap(),
                message: s(&row["msg"]),
                body: s(&row["body"]),
            };
            let recovery = match classify_400_recovery(Some(&facts)) {
                None => "",
                Some(Recovery400::ContentExists) => "content_exists",
                Some(Recovery400::ToolSchema) => "tool_schema",
            };
            assert_eq!(json!(recovery), row["recovery"], "{line}");
            let tool = tool_schema_400_tool_name(&facts);
            assert_eq!(
                json!([tool.clone().unwrap_or_default(), tool.is_some()]),
                row["tool"],
                "{line}"
            );
            assert_eq!(
                json!(friendly_message_from_body(&facts.body)),
                row["friendly"]
            );
            assert_eq!(
                json!(extract_named_tool(&facts.message).unwrap_or_default()),
                row["named"],
                "{line}"
            );
        } else if row.get("filter").is_some() {
            let tools = strings(&row["filter"]);
            let names = strings(&row["names"]);
            let nul = |v: &Value| if v.is_null() { json!([]) } else { v.clone() };
            assert_eq!(
                json!(filter_descriptors_by_names(&tools, &names)),
                nul(&row["out"]),
                "{line}"
            );
            assert_eq!(json!(descriptor_names(&tools)), nul(&row["dn"]), "{line}");
            let probe = s(&row["probe"]);
            assert_eq!(
                json!(pass_advertised_tool(&names, &probe)),
                row["adv"],
                "{line}"
            );
            assert_eq!(
                json!(normalize_tool_name_for_match(&probe)),
                row["norm"],
                "{line}"
            );
        } else if row.get("quar").is_some() {
            let mut list = Vec::new();
            let added: Vec<bool> = strings(&row["quar"])
                .iter()
                .map(|name| record_quarantine(&mut list, name))
                .collect();
            assert_eq!(
                json!(added),
                if row["added"].is_null() {
                    json!([])
                } else {
                    row["added"].clone()
                },
                "{line}"
            );
            assert_eq!(
                json!(list),
                if row["list"].is_null() {
                    json!([])
                } else {
                    row["list"].clone()
                },
                "{line}"
            );
        } else if let Some(args) = row.get("hint") {
            let a = args.as_array().unwrap();
            let channel = ChannelFacts {
                provider: s(&a[0]),
                model: s(&a[1]),
                base_url: s(&a[2]),
            };
            let status = HttpStatusFacts {
                status_code: a[4].as_i64().unwrap(),
                message: String::new(),
                body: s(&a[3]),
            };
            let got = known_error_hint_key(Some(&channel), Some(&status)).unwrap_or_default();
            assert_eq!(json!(got), row["key"], "{line}");
        }
    }
    assert!(rows > 2000);
}

#[test]
fn hint_needs_both_error_layers() {
    let channel = ChannelFacts {
        provider: "grok".into(),
        model: "grok-4-multi-agent".into(),
        base_url: String::new(),
    };
    let status = HttpStatusFacts {
        status_code: 400,
        message: "Client-side tools".into(),
        body: String::new(),
    };
    assert!(known_error_hint_key(Some(&channel), Some(&status)).is_some());
    assert!(known_error_hint_key(None, Some(&status)).is_none());
    assert!(known_error_hint_key(Some(&channel), None).is_none());
}

#[test]
fn advertised_and_normalized_names() {
    let pass = vec!["mcp_tool_unsafe".to_string(), "read_file".to_string()];
    assert!(pass_advertised_tool(&pass, "mcp tool/unsafe"));
    assert!(pass_advertised_tool(&pass, "READ-FILE"));
    assert!(!pass_advertised_tool(&pass, "temperature"));
    assert!(!pass_advertised_tool(&pass, "  "));
    assert!(!pass_advertised_tool(&pass, "写"));
    assert_eq!(normalize_tool_name_for_match(" A_b-9 写"), "ab9");
}

#[test]
fn error_facts_missing_is_terminal() {
    assert!(classify_400_recovery(None).is_none());
    let ok = HttpStatusFacts {
        status_code: 500,
        message: "content exists".into(),
        body: String::new(),
    };
    assert!(classify_400_recovery(Some(&ok)).is_none());
}

#[test]
fn tool_name_length_limit() {
    let long = format!("a{}", "b".repeat(63));
    let over = format!("a{}", "b".repeat(64));
    assert_eq!(
        extract_named_tool(&format!("bad '{long}' here")),
        Some(long)
    );
    assert_eq!(extract_named_tool(&format!("bad '{over}' here")), None);
}

#[test]
fn stopwords_are_not_tools() {
    for word in ["error", "message", "type", "name", "param", "Parameter"] {
        assert_eq!(
            extract_named_tool(&format!("bad '{word}' x")),
            None,
            "{word}"
        );
    }
    assert_eq!(extract_named_tool("bad 'errors' x"), Some("errors".into()));
    assert_eq!(extract_named_tool("bad 'names' x"), Some("names".into()));
    // Not JSON: the body is not read for a message.
    assert_eq!(friendly_message_from_body("[\"message\"]"), "");
    assert_eq!(friendly_message_from_body("{\"message\": \"hi \"}"), "hi");
}
