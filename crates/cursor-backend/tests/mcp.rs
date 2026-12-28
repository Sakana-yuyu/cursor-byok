//! Replays recorded MCP scanner and trust scenarios and compares the results
//! with Go. The scan scenarios write real files; paths are compared with the
//! test folder masked.

use std::collections::HashMap;

use cursor_backend::config::McpTrustRecord;
use cursor_backend::mcp_scanner::*;
use cursor_backend::mcp_trust::{self, TrustFailure};
use serde_json::{Value, json};

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn map_of(value: &Value) -> std::collections::BTreeMap<String, String> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), s(v)))
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

fn config(value: &Value) -> McpServerConfig {
    McpServerConfig {
        identifier: s(&value["identifier"]),
        name: s(&value["name"]),
        source: s(&value["source"]),
        config_path: s(&value["config_path"]),
        scope: match value["scope"].as_str().unwrap() {
            "workspace" => McpConfigScope::Workspace,
            "user" => McpConfigScope::User,
            _ => McpConfigScope::Other,
        },
        transport: s(&value["transport"]),
        command: s(&value["command"]),
        args: strings(&value["args"]),
        env: map_of(&value["env"]),
        cwd: s(&value["cwd"]),
        url: s(&value["url"]),
        headers: map_of(&value["headers"]),
        configured_enabled: value["configured_enabled"].as_bool().unwrap(),
        enabled: value["enabled"].as_bool().unwrap(),
        runtime_scope: s(&value["runtime_scope"]),
    }
}

fn config_json(config: &McpServerConfig) -> Value {
    json!({
        "identifier": config.identifier, "name": config.name, "source": config.source,
        "config_path": config.config_path, "scope": config.scope.as_str(),
        "transport": config.transport, "command": config.command, "args": config.args,
        "env": config.env, "cwd": config.cwd, "url": config.url, "headers": config.headers,
        "configured_enabled": config.configured_enabled, "enabled": config.enabled,
        "runtime_scope": config.runtime_scope,
    })
}

fn servers_json(servers: &std::collections::BTreeMap<String, NormalizedServer>) -> Value {
    Value::Array(
        servers
            .iter()
            .map(|(key, v)| {
                json!({"key": key, "name": v.server_name, "id": v.server_identifier,
                "transport": v.transport, "command": v.command, "args": v.args,
                "env": v.env, "url": v.url, "headers": v.headers, "cwd": v.cwd, "enabled": v.enabled})
            })
            .collect(),
    )
}

/// Go writes a nil map as `null`; an empty one means the same here.
fn tidy(value: &Value) -> Value {
    match value {
        Value::Null => json!({}),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), tidy(v))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(tidy).collect()),
        other => other.clone(),
    }
}

fn mask(value: &Value, root: &str) -> Value {
    match value {
        Value::String(text) => {
            let slashed = root.replace('\\', "/");
            let mut out = text.replace(root, "ROOT");
            out = out.replace(&slashed, "ROOT");
            out = out.replace(&slashed.to_lowercase(), "ROOT");
            out = out.replace(&root.to_lowercase(), "ROOT");
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| mask(v, root)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), mask(v, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn bool_map(value: &Value) -> Option<HashMap<String, bool>> {
    value.as_object().map(|map| {
        map.iter()
            .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
            .collect()
    })
}

#[test]
fn scenarios_match_go() {
    let mut scans = 0;
    for (n, line) in include_str!("golden/mcp.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {n}");
        match row["kind"].as_str().unwrap() {
            "url" => {
                let raw = s(&row["raw"]);
                assert_eq!(url_origin(&raw), s(&row["origin"]), "{at} origin {raw:?}");
                assert_eq!(redact_url(&raw), s(&row["redact"]), "{at} redact {raw:?}");
                assert_eq!(
                    url_scheme_class(&raw),
                    s(&row["class"]),
                    "{at} class {raw:?}"
                );
            }
            "cmd" => {
                let raw = s(&row["raw"]);
                assert_eq!(command_basename(&raw), s(&row["base"]), "{at}");
                assert_eq!(command_shape_class(&raw), s(&row["class"]), "{at}");
            }
            "scope" => {
                let raw = s(&row["raw"]);
                let expected = |field: &str| {
                    let recorded = s(&row[field]);
                    // Go 样本录制于 E 盘。只有省略盘符的根路径随测试目录切换盘符。
                    #[cfg(windows)]
                    if let Some((_, path)) = raw.split_once(':') {
                        let path = std::path::Path::new(path.trim());
                        if path.has_root() && !path.is_absolute() {
                            let root = std::path::absolute("/").unwrap();
                            let root = root.to_string_lossy().replace('\\', "/").to_lowercase();
                            return recorded.replacen(
                                "workspace:e:/",
                                &format!("workspace:{root}"),
                                1,
                            );
                        }
                    }
                    recorded
                };
                assert_eq!(normalize_runtime_scope(&raw), expected("out"), "{at}");
                assert_eq!(runtime_entry_key(&raw, " ID "), expected("key"), "{at}");
            }
            "transport" => {
                let raw = s(&row["raw"]);
                assert_eq!(normalize_transport(&raw), s(&row["norm"]), "{at}");
                assert_eq!(transport_kind(&raw), s(&row["tk"]), "{at}");
            }
            "json" => {
                let text = s(&row["text"]);
                for (name, got) in [
                    ("mcp", parse_json_under_key(text.as_bytes(), "mcpServers")),
                    ("vscode", parse_json_under_key(text.as_bytes(), "servers")),
                    ("zcode", parse_zcode_json(text.as_bytes())),
                ] {
                    let want = &row[name];
                    assert_eq!(got.is_err(), want["err"].as_bool().unwrap(), "{at} {name}");
                    let got = got.unwrap_or_default();
                    assert_eq!(
                        tidy(&servers_json(&got)),
                        tidy(&want["servers"]),
                        "{at} {name}\n{text}"
                    );
                }
            }
            "toml" => {
                let text = s(&row["text"]);
                let got = parse_codex_toml(text.as_bytes());
                assert_eq!(
                    tidy(&servers_json(&got)),
                    tidy(&row["servers"]),
                    "{at}\n{text}"
                );
            }
            "scan" => {
                scans += 1;
                let go_root = s(&row["root"]);
                let root =
                    std::env::temp_dir().join(format!("mcpscan-rs-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                for (rel, content) in row["files"].as_object().unwrap() {
                    let path = root.join(rel);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, content.as_str().unwrap()).unwrap();
                }
                std::fs::create_dir_all(root.join("Home")).unwrap();
                std::fs::create_dir_all(root.join("WS")).unwrap();
                let root_text = root.to_string_lossy().into_owned();
                let home = root.join("Home").to_string_lossy().into_owned();
                let ws = if row["use_ws"].as_bool().unwrap() {
                    root.join("WS").to_string_lossy().into_owned()
                } else {
                    s(&row["ws"])
                };
                let settings = McpScanSettings {
                    enabled: row["settings"]["enabled"].as_bool().unwrap(),
                    sources: bool_map(&row["settings"]["sources"]),
                    disabled_servers: bool_map(&row["settings"]["disabled"]),
                };
                let got = scan_configs(Some(&home), &ws, &settings);
                let got_json: Vec<Value> = got
                    .iter()
                    .map(|c| {
                        let mut value = config_json(c);
                        value["shape"] = json!(config_shape_fingerprint(c));
                        value["hint"] = json!(build_use_hint(c));
                        value
                    })
                    .collect();
                let want = row["configs"].clone();
                assert_eq!(
                    tidy(&mask(&Value::Array(got_json), &root_text)),
                    tidy(&mask(&want, &go_root)),
                    "{at}"
                );
                let effective: Vec<String> = effective_configs(&got)
                    .iter()
                    .map(|c| format!("{}|{}", c.identifier, c.runtime_scope))
                    .collect();
                assert_eq!(
                    mask(&json!(effective), &root_text),
                    mask(&row["effective"], &go_root),
                    "{at} effective"
                );
                let _ = std::fs::remove_dir_all(&root);
            }
            "direct" => {
                let configs: Vec<McpServerConfig> = row["configs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(config)
                    .collect();
                for (i, (config, want)) in configs
                    .iter()
                    .zip(row["configs"].as_array().into_iter().flatten())
                    .enumerate()
                {
                    assert_eq!(
                        config_shape_fingerprint(config),
                        s(&want["shape"]),
                        "{at} shape {i}"
                    );
                    assert_eq!(build_use_hint(config), s(&want["hint"]), "{at} hint {i}");
                }
                let got: Vec<Value> = effective_configs(&configs)
                    .iter()
                    .map(config_json)
                    .collect();
                assert_eq!(
                    tidy(&Value::Array(got)),
                    tidy(&Value::Array(
                        row["effective"].as_array().cloned().unwrap_or_default()
                    )),
                    "{at} effective"
                );
            }
            "trust" => {
                let cfg = config(&row["cfg"]);
                assert_eq!(mcp_trust::fingerprint(&cfg), s(&row["fp"]), "{at} fp");
                let record = mcp_trust::new_record(&cfg);
                assert_eq!(record.is_err(), row["rec_err"].as_bool().unwrap(), "{at}");
                if let Ok(record) = record {
                    assert_eq!(record.runtime_scope, s(&row["rec"]["scope"]), "{at}");
                    assert_eq!(record.identifier, s(&row["rec"]["id"]), "{at}");
                    assert_eq!(record.fingerprint, s(&row["rec"]["fp"]), "{at}");
                }
                let preview = mcp_trust::build_preview(&cfg);
                assert_eq!(preview.source_path, s(&row["preview"]["source"]), "{at}");
                assert_eq!(preview.command_preview, s(&row["preview"]["cmd"]), "{at}");
                assert_eq!(
                    preview.trust_argument_count as u64,
                    row["preview"]["args"].as_u64().unwrap(),
                    "{at}"
                );
                assert_eq!(preview.url_origin, s(&row["preview"]["origin"]), "{at}");
                assert_eq!(preview.cwd, s(&row["preview"]["cwd"]), "{at}");
                let records: Vec<McpTrustRecord> = row["records"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| McpTrustRecord {
                        runtime_scope: s(&r["scope"]),
                        identifier: s(&r["id"]),
                        fingerprint: s(&r["fp"]),
                    })
                    .collect();
                let want = &row["require"];
                match mcp_trust::require_trust(&cfg, &records) {
                    Ok(()) => assert!(want["ok"].as_bool().unwrap(), "{at}"),
                    Err(TrustFailure::Invalid(message)) => {
                        assert_eq!(message, s(&want["invalid"]), "{at}")
                    }
                    Err(TrustFailure::Required(got)) => {
                        let w = &want["required"];
                        assert_eq!(got.runtime_scope, s(&w["scope"]), "{at}");
                        assert_eq!(got.identifier, s(&w["id"]), "{at}");
                        assert_eq!(got.fingerprint, s(&w["fp"]), "{at}");
                        assert_eq!(got.source_path, s(&w["source"]), "{at}");
                        assert_eq!(got.command_preview, s(&w["cmd"]), "{at}");
                        assert_eq!(got.trust_argument_count as u64, w["args"].as_u64().unwrap());
                        assert_eq!(got.url_origin, s(&w["origin"]), "{at}");
                        assert_eq!(got.cwd, s(&w["cwd"]), "{at}");
                        assert_eq!(got.to_string(), s(&w["msg"]), "{at}");
                    }
                }
            }
            other => panic!("unknown row kind {other}"),
        }
    }
    assert_eq!(scans, 250);
}
