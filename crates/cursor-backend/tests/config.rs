//! Parity with the Go implementation, replayed from recorded behaviour, and
//! the store's handling of the user's file.

use cursor_backend::config::{Config, Store, default_config, normalize};
use serde::Deserialize;

#[derive(Deserialize)]
struct NormalizeCase {
    input: serde_json::Value,
    output: Option<serde_json::Value>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct YamlCase {
    yaml: String,
    config: serde_json::Value,
}

fn config(value: serde_json::Value) -> Config {
    serde_json::from_value(value).expect("recorded config deserializes")
}

fn replay(cases: &str) {
    let mut failures = Vec::new();
    for (number, line) in cases.lines().enumerate() {
        let case: NormalizeCase = serde_json::from_str(line).expect("case parses");
        let actual = normalize(&config(case.input));
        match (actual, case.output, case.error) {
            (Ok(actual), Some(expected), _) => {
                let expected = config(expected);
                if actual != expected {
                    failures.push(format!(
                        "case {number}:\n rust {actual:#?}\n go {expected:#?}"
                    ));
                }
            }
            (Err(actual), None, Some(expected)) => {
                // Go's JSON decoder words its errors differently.
                let actual = actual.to_string();
                let matches = actual == expected
                    || actual
                        .split_once("JSON string array:")
                        .is_some_and(|(head, _)| expected.starts_with(head));
                if !matches {
                    failures.push(format!("case {number}: rust {actual:?}, go {expected:?}"));
                }
            }
            (actual, output, error) => failures.push(format!(
                "case {number}: rust {:?}, go ok={} error={error:?}",
                actual.map(|_| "ok").map_err(|e| e.to_string()),
                output.is_some(),
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches, first ones:\n{}",
        failures.len(),
        failures[..failures.len().min(3)].join("\n")
    );
}

#[test]
fn normalization_matches_go() {
    replay(include_str!("golden/config_normalize.jsonl"));
}

#[test]
#[cfg(windows)]
fn workspace_trust_matches_go() {
    replay(include_str!("golden/config_trust_windows.jsonl"));
}

#[test]
fn reads_files_written_by_go() {
    for (number, line) in include_str!("golden/config_yaml.jsonl").lines().enumerate() {
        let case: YamlCase = serde_json::from_str(line).expect("case parses");
        let directory = scratch(&format!("go-yaml-{number}"));
        let path = directory.join("config.yaml");
        std::fs::write(&path, &case.yaml).unwrap();
        let loaded = Store::with_grok_profile(&path, false).load().unwrap();
        assert_eq!(loaded, config(case.config), "file {number}:\n{}", case.yaml);
        std::fs::remove_dir_all(directory).unwrap();
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let directory =
        std::env::temp_dir().join(format!("cursor-config-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn creates_and_reloads_a_missing_file() {
    let directory = scratch("create");
    let path = directory.join("nested").join("config.yaml");
    let store = Store::with_grok_profile(&path, true);
    let created = store.load().unwrap();
    assert!(created.routing.grok_build_chat_picker);
    assert!(path.is_file());
    let reloaded = store.load().unwrap();
    assert_eq!(reloaded, normalize(&created).unwrap());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn absent_switches_keep_their_defaults() {
    let directory = scratch("defaults");
    let path = directory.join("config.yaml");
    // Hand-written: nulls, numbers where text is expected, unknown keys.
    std::fs::write(
        &path,
        "log:\nmodelAdapters:\ndelegation:\n  groups:\nbackendListenAddr: ~\n\
         lastAgentModelHash: 12345\nsomethingElse: 1\n",
    )
    .unwrap();
    let loaded = Store::with_grok_profile(&path, false).load().unwrap();
    assert!(loaded.delegation.enabled);
    assert!(loaded.billing_query.enabled);
    assert_eq!(loaded.backend_listen_addr, "127.0.0.1:18090");
    assert_eq!(loaded.last_agent_model_hash, "12345");

    std::fs::write(&path, "").unwrap();
    assert!(
        Store::with_grok_profile(&path, false)
            .load()
            .unwrap()
            .delegation
            .enabled
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_broken_file_is_left_alone() {
    let directory = scratch("broken");
    let path = directory.join("config.yaml");
    for text in ["modelAdapters: [", "modelAdapters:\n- type: openai\n"] {
        std::fs::write(&path, text).unwrap();
        assert!(Store::with_grok_profile(&path, false).load().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn saving_round_trips_every_section() {
    let directory = scratch("save");
    let path = directory.join("config.yaml");
    let store = Store::with_grok_profile(&path, false);
    let mut config = default_config();
    config.routing.policy.enabled = true;
    config.routing.policy.session_affinity = true;
    config.routing.policy.max_failover_attempts = 3;
    let mut adapter = cursor_backend::config::ModelAdapterConfig {
        display_name: "yes".into(),
        kind: "openai".into(),
        base_url: "https://api.example.com/v1".into(),
        api_key: "0012".into(),
        tooltip_data: "null".into(),
        model_id: "1.50".into(),
        ..Default::default()
    };
    adapter.pricing = Some(cursor_backend::config::ModelPricing {
        cache_read: Some(0.25),
        known: true,
        ..Default::default()
    });
    config.model_adapters.push(adapter);

    let saved = store.save(&config).unwrap();
    // A generated ID ends in a newline that reading it back trims, as in Go.
    assert_eq!(store.load().unwrap(), normalize(&saved).unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    for key in [
        "sessionaffinity: true",
        "maxfailoverattempts: 3",
        "cacheread: 0.25",
    ] {
        assert!(text.contains(key), "{key} missing:\n{text}");
    }
    if let Some(copy) = std::env::var_os("CURSOR_CONFIG_COPY") {
        std::fs::copy(&path, copy).unwrap();
    }
    std::fs::remove_dir_all(directory).unwrap();
}
