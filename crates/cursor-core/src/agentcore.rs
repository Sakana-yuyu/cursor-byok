//! The Rust port of `internal/backend/agent/core/` (package `runtimecore`).

use serde_json::{Map, Value, json};

// ---------- mcp.go ----------

/// Reproduces Go's `json.Unmarshal` leading-character error for inputs that
/// are not JSON at all: `invalid character '<c>' looking for beginning of value`.
/// serde reports a different text, so shape the message ourselves.
fn go_json_error(raw: &[u8], serde_err: &serde_json::Error) -> String {
    let _ = serde_err;
    let first = raw
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace())
        .unwrap_or(0);
    let shown = match first {
        0x00 => "\\x00".to_string(),
        0x01 => "\\x01".to_string(),
        0x02 => "\\x02".to_string(),
        0x07 => "\\a".to_string(),
        b if b < 0x20 => format!("\\x{b:02x}"),
        b if b < 0x80 => (b as char).to_string(),
        _ => "ÿ".to_string(),
    };
    format!("invalid character '{shown}' looking for beginning of value")
}

/// Port of `DecodeMCPToolPayload` (`mcp.go:18`).
/// `raw` is a Go `[]byte`, which crosses JSON as base64 (null → empty string).
pub fn decode_mcp_tool_payload(raw: String) -> Result<Value, String> {
    use base64::Engine;
    let mut server = String::new();
    let mut provider = String::new();
    let mut tool_name = String::new();
    let mut name = String::new();
    let mut arguments = Map::new();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .unwrap_or_default();
    if bytes.is_empty() {
        return Ok(payload_json(
            &server, &provider, &tool_name, &name, arguments,
        ));
    }
    let decoded: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return Err(go_json_error(&bytes, &e)),
    };
    if decoded.is_null() {
        return Ok(payload_json(
            &server, &provider, &tool_name, &name, arguments,
        ));
    }
    if !decoded.is_object() {
        let kind = match decoded {
            Value::Array(_) => "array",
            Value::String(_) => "string",
            Value::Bool(_) => "bool",
            _ => "number",
        };
        return Err(format!(
            "json: cannot unmarshal {kind} into Go value of type map[string]interface {{}}"
        ));
    }
    server = decode_json_string_value(decoded.get("server"));
    provider = decode_json_string_value(decoded.get("providerIdentifier"));
    tool_name = decode_json_string_value(decoded.get("toolName"));
    name = decode_json_string_value(decoded.get("name"));
    arguments = decode_json_object_like(decoded.get("arguments"));
    if arguments.is_empty() {
        arguments = decode_json_object_like(decoded.get("args"));
    }
    Ok(payload_json(
        &server, &provider, &tool_name, &name, arguments,
    ))
}

fn payload_json(
    server: &str,
    provider: &str,
    tool_name: &str,
    name: &str,
    arguments: Map<String, Value>,
) -> Value {
    json!({
        "Server": server,
        "ProviderIdentifier": provider,
        "ToolName": tool_name,
        "Name": name,
        "Arguments": Value::Object(arguments),
    })
}

/// Port of `decodeJSONStringValue` (`mcp.go:70`).
fn decode_json_string_value(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// Port of `decodeJSONObjectLike` (`mcp.go:78`): object passes through,
/// a JSON string holding an object gets decoded, anything else → {}.
fn decode_json_object_like(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(o)) => o.clone(),
        Some(Value::String(s)) => decode_json_object_bytes(s.as_bytes()),
        _ => Map::new(),
    }
}

/// Port of `decodeJSONObjectBytes` (`mcp.go:96`).
fn decode_json_object_bytes(raw: &[u8]) -> Map<String, Value> {
    let trimmed = String::from_utf8_lossy(raw);
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return Map::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(o)) => o,
        _ => Map::new(),
    }
}

/// Port of `InferMCPServerIdentifier` (`mcp.go:46`): text before the first '-'.
pub fn infer_mcp_server_identifier(name: String) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Some(idx) = trimmed.find('-')
        && idx > 0
    {
        return Ok(trimmed[..idx].trim().to_string());
    }
    Ok(String::new())
}

/// Port of `InferMCPToolName` (`mcp.go:58`): strips the `<server>-` prefix.
pub fn infer_mcp_tool_name(server_identifier: String, name: String) -> Result<String, String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Ok(String::new());
    }
    let trimmed_server = server_identifier.trim();
    if !trimmed_server.is_empty() {
        let prefix = format!("{trimmed_server}-");
        if trimmed_name.starts_with(&prefix) {
            return Ok(trimmed_name[prefix.len()..].trim().to_string());
        }
    }
    Ok(trimmed_name.to_string())
}

// ---------- subagent_capability.go ----------

const SUBAGENT_TYPE_LONG_CONTEXT_READ: &str = "longContextRead";

/// Port of `ResolveSubagentCapability` (`subagent_capability.go:81`):
/// explore/longContextRead must be readonly; other types accept either.
pub fn resolve_subagent_capability(subagent_type: String, readonly: bool) -> Result<Value, String> {
    let type_name = subagent_type.trim().to_string();
    if type_name.is_empty() {
        return Err("subagent type is required".to_string());
    }
    if matches!(type_name.as_str(), "explore" | "longContextRead") && !readonly {
        return Err(format!("subagent type {type_name:?} must be readonly"));
    }
    let _ = SUBAGENT_TYPE_LONG_CONTEXT_READ;
    Ok(json!({
        "Type": type_name,
        "Readonly": readonly,
    }))
}

// ---------- subagent_registry.go ----------

/// Port of `builtinSubagentProfiles` (`subagent_registry.go:26`):
/// (PromptFragment, DefaultModelID, MaxSteps, ToolWhitelist).
fn builtin_subagent_profile(key: &str) -> Option<(&'static str, &'static str, i64, Vec<String>)> {
    match key {
        "explore" => Some((
            "你是代码库快速探索助手：优先用 Grep/Glob/Read 精确定位，避免无谓的大范围列举；只报告与任务直接相关的发现，不修改任何文件。",
            "",
            0,
            vec![],
        )),
        "generalPurpose" => Some((
            "你是通用编码助手，独立完成委派任务：先梳理问题与验收点再动手，遵循仓库既有约定，完成后用简洁中文汇报结果与验证方式。",
            "",
            0,
            vec![],
        )),
        "browserUse" => Some((
            "你是浏览器自动化助手：优先通过截图观察页面当前状态，验证行为时一次只改一个变量，失败时先查看页面再决定下一步。",
            "",
            0,
            vec![],
        )),
        _ => None,
    }
}

/// Port of `subagentModelOverrideLookupKeys` (`types.go:34`):
/// the type plus its alias (generalPurpose↔explore, browserUse↔browser-use).
fn subagent_model_override_lookup_keys(subagent_type: &str) -> Vec<String> {
    let trimmed = subagent_type.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![trimmed.to_string()];
    match trimmed {
        "generalPurpose" => keys.push("explore".to_string()),
        "explore" => keys.push("generalPurpose".to_string()),
        "browserUse" => keys.push("browser-use".to_string()),
        "browser-use" => keys.push("browserUse".to_string()),
        _ => {}
    }
    keys
}

/// Port of `LookupSubagentProfile` (`subagent_registry.go:38`).
pub fn lookup_subagent_profile(subagent_type: String) -> Result<Value, String> {
    let trimmed = subagent_type.trim();
    if trimmed.is_empty() {
        return Ok(
            json!([{"PromptFragment":"","DefaultModelID":"","MaxSteps":0,"ToolWhitelist":null}, false]),
        );
    }
    for key in subagent_model_override_lookup_keys(trimmed) {
        if let Some((fragment, model, steps, whitelist)) = builtin_subagent_profile(&key) {
            return Ok(json!([{
                "PromptFragment": fragment,
                "DefaultModelID": model,
                "MaxSteps": steps,
                "ToolWhitelist": whitelist,
            }, true]));
        }
    }
    Ok(json!([{"PromptFragment":"","DefaultModelID":"","MaxSteps":0,"ToolWhitelist":null}, false]))
}

/// Port of `ApplySubagentPromptFragment` (`subagent_registry.go:55`):
/// runtime override wins; empty override disables; builtin otherwise.
pub fn apply_subagent_prompt_fragment(
    subagent_type: String,
    prompt: String,
    overrides: Value,
) -> Result<String, String> {
    let trimmed_type = subagent_type.trim();
    let mut fragment = String::new();
    let overrides_map = overrides.as_object();
    if let Some(value) = overrides_map.and_then(|m| m.get(trimmed_type)) {
        fragment = value.as_str().unwrap_or("").trim().to_string();
    } else {
        // builtin lookup via the same alias chain
        for key in subagent_model_override_lookup_keys(trimmed_type) {
            if let Some((frag, _, _, _)) = builtin_subagent_profile(&key) {
                fragment = frag.trim().to_string();
                break;
            }
        }
    }
    if fragment.is_empty() {
        return Ok(prompt);
    }
    let base = prompt.trim();
    if base.is_empty() {
        return Ok(fragment);
    }
    Ok(format!("{base}\n\n{fragment}"))
}

/// Serializes `SubagentModelOverrideSelection` for the binary wire schema:
/// every field present with its snake_case key (omitempty only affects the
/// JSON comparison, which drops zero fields anyway).
fn selection_json(sel: &Value) -> Value {
    let get_str = |k: &str| sel.get(k).and_then(Value::as_str).unwrap_or("");
    let get_bool = |k: &str| sel.get(k).and_then(Value::as_bool).unwrap_or(false);
    let get_int = |k: &str| sel.get(k).and_then(Value::as_i64).unwrap_or(0);
    json!({
        "subagent_type": get_str("subagent_type"),
        "selection": get_str("selection"),
        "model_id": get_str("model_id"),
        "max_mode": get_bool("max_mode"),
        "parameter_count": get_int("parameter_count"),
        "built_in_model": get_bool("built_in_model"),
        "is_variant_string_representation": get_bool("is_variant_string_representation"),
    })
}

/// Port of `LookupSubagentModelOverride` (`types.go:22`):
/// returns the selection, the key it matched, and whether it matched.
pub fn lookup_subagent_model_override(
    overrides: Value,
    subagent_type: String,
) -> Result<Value, String> {
    let empty = json!([selection_json(&Value::Null), "", false]);
    let Some(map) = overrides.as_object() else {
        return Ok(empty);
    };
    if map.is_empty() {
        return Ok(empty);
    }
    for key in subagent_model_override_lookup_keys(&subagent_type) {
        if let Some(sel) = map.get(&key) {
            return Ok(json!([selection_json(sel), key, true]));
        }
    }
    Ok(empty)
}
