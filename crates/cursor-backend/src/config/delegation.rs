//! Multitask delegation settings.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::{
    ConfigError, DelegationConfig, DelegationExecutorConfig, DelegationSupervisionConfig,
    ModelAdapterConfig, SubagentProfileOverride, VisionDelegationConfig, lower,
};

const DEFAULT_MAX_CONCURRENCY: i64 = 4;
const DEFAULT_FAILOVER_LIMIT: i64 = 3;
const DEFAULT_PROBE_TIMEOUT: i64 = 5;
const MAXIMUM_PROBE_TIMEOUT: i64 = 30;
const DEFAULT_EXECUTION_TIMEOUT: i64 = 120;
const MAXIMUM_EXECUTION_TIMEOUT: i64 = 7200;
const MAXIMUM_OUTPUT_LIMIT: i64 = 4 * 1024 * 1024;
const TEMPLATE_TOKENS: [&str; 3] = ["{{prompt}}", "{{workspace}}", "{{readonly}}"];

static SECRET_LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:(?-u:\b)(?:sk|rk|pk|ghp|github_pat|xox[baprs]-|AIza|AKIA)[a-z0-9_-]{8,}(?-u:\b)|(?-u:\b)Bearer[\t\n\f\r ]+[^\t\n\f\r ]+|(?:api[_ -]?key|access[_ -]?token|secret|password)[\t\n\f\r ]*[:=][\t\n\f\r ]*[^\t\n\f\r ,;]+)",
    )
    .expect("secret pattern compiles")
});

pub(super) fn default_delegation() -> DelegationConfig {
    DelegationConfig {
        enabled: true,
        max_concurrency: DEFAULT_MAX_CONCURRENCY,
        executor_failover_limit: DEFAULT_FAILOVER_LIMIT,
        supervision: DelegationSupervisionConfig {
            max_corrections: 2,
            max_retries: 1,
            max_rounds: 8,
            ..Default::default()
        },
        vision_delegation: VisionDelegationConfig {
            mode: "auto".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(super) fn normalize(
    input: &DelegationConfig,
    adapters: &[ModelAdapterConfig],
) -> Result<DelegationConfig, ConfigError> {
    let models: HashSet<&str> = adapters
        .iter()
        .map(|adapter| adapter.id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    let positive = |value: i64, fallback: i64| if value <= 0 { fallback } else { value };
    let mut output = DelegationConfig {
        enabled: input.enabled,
        max_concurrency: positive(input.max_concurrency, DEFAULT_MAX_CONCURRENCY),
        executor_failover_limit: positive(input.executor_failover_limit, DEFAULT_FAILOVER_LIMIT),
        vision_delegation: normalize_vision(&input.vision_delegation, &models),
        subagent_profiles: normalize_profiles(&input.subagent_profiles),
        executors: normalize_executors(&input.executors)?,
        ..Default::default()
    };

    let mut group_ids = HashSet::new();
    for (index, group) in input.groups.iter().enumerate() {
        let mut group = group.clone();
        group.id = group.id.trim().to_string();
        if group.id.is_empty() {
            group.id = format!("delegation-group-{}", index + 1);
        }
        if !group_ids.insert(group.id.clone()) {
            continue;
        }
        group.name = group.name.trim().to_string();
        if group.name.is_empty() {
            group.name.clone_from(&group.id);
        }
        group.execution_mode = match lower(&group.execution_mode).as_str() {
            mode @ ("cursor" | "local") => mode.to_string(),
            _ => "auto".into(),
        };
        let mut model_ids = Vec::<String>::new();
        for id in &group.model_ids {
            let id = id.trim();
            if models.contains(id) && !model_ids.iter().any(|known| known == id) {
                model_ids.push(id.to_string());
            }
        }
        group.model_ids = model_ids;
        group.default_model_id = group.default_model_id.trim().to_string();
        if !group.model_ids.contains(&group.default_model_id) {
            group.default_model_id = group.model_ids.first().cloned().unwrap_or_default();
        }
        if group.model_ids.is_empty() {
            group.enabled = false;
        }
        group.tool_permissions = group
            .tool_permissions
            .iter()
            .map(|(key, value)| (key.trim().to_string(), *value))
            .filter(|(key, _)| !key.is_empty())
            .collect();
        output.groups.push(group);
    }
    output.supervision = normalize_supervision(&input.supervision, &models, &group_ids);
    Ok(output)
}

/// With nothing configured to check against, references are kept as written.
fn known_or_empty(value: &str, known: &HashSet<&str>) -> String {
    let value = value.trim();
    if known.is_empty() || known.contains(value) {
        value.to_string()
    } else {
        String::new()
    }
}

fn normalize_supervision(
    input: &DelegationSupervisionConfig,
    models: &HashSet<&str>,
    group_ids: &HashSet<String>,
) -> DelegationSupervisionConfig {
    let groups: HashSet<&str> = group_ids.iter().map(String::as_str).collect();
    let positive = |value: i64, fallback: i64| if value <= 0 { fallback } else { value };
    DelegationSupervisionConfig {
        supervisor_model_id: known_or_empty(&input.supervisor_model_id, models),
        reviewer_model_id: known_or_empty(&input.reviewer_model_id, models),
        worker_group_id: known_or_empty(&input.worker_group_id, &groups),
        max_corrections: positive(input.max_corrections, 2),
        max_retries: positive(input.max_retries, 1),
        max_rounds: positive(input.max_rounds, 8),
        ..input.clone()
    }
}

/// A vision delegation without a usable model is switched off.
fn normalize_vision(
    input: &VisionDelegationConfig,
    models: &HashSet<&str>,
) -> VisionDelegationConfig {
    let vision_model_id = known_or_empty(&input.vision_model_id, models);
    VisionDelegationConfig {
        enabled: input.enabled && !vision_model_id.is_empty(),
        vision_model_id,
        mode: match lower(&input.mode).as_str() {
            mode @ ("describe" | "ocr") => mode.to_string(),
            _ => "auto".into(),
        },
    }
}

fn normalize_profiles(input: &[SubagentProfileOverride]) -> Vec<SubagentProfileOverride> {
    let mut output = Vec::<SubagentProfileOverride>::new();
    for item in input {
        let subagent_type = item.subagent_type.trim();
        if subagent_type.is_empty() || output.iter().any(|o| o.subagent_type == subagent_type) {
            continue;
        }
        output.push(SubagentProfileOverride {
            subagent_type: subagent_type.into(),
            prompt_fragment: item.prompt_fragment.trim().into(),
        });
    }
    output
}

fn valid_executor_id(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
        && id.bytes().next().is_some_and(|b| !b"-_.".contains(&b))
}

fn valid_environment_name(name: &str) -> bool {
    name.bytes()
        .enumerate()
        .all(|(index, b)| b.is_ascii_uppercase() || b == b'_' || (index > 0 && b.is_ascii_digit()))
}

fn timeout(value: i64, fallback: i64, maximum: i64) -> i64 {
    if value <= 0 {
        fallback
    } else {
        value.min(maximum)
    }
}

fn normalize_executors(
    input: &[DelegationExecutorConfig],
) -> Result<Vec<DelegationExecutorConfig>, ConfigError> {
    let mut output = Vec::<DelegationExecutorConfig>::new();
    for executor in input {
        let mut executor = executor.clone();
        executor.id = lower(&executor.id);
        if executor.id.is_empty() {
            continue;
        }
        let id = executor.id.clone();
        let fail = |reason: &str| {
            let space = if reason.starts_with(':') { "" } else { " " };
            ConfigError::new(format!("executor {id:?}{space}{reason}"))
        };
        if !valid_executor_id(&id) {
            return Err(fail("id is invalid"));
        }
        if output.iter().any(|known| known.id == id) {
            return Err(fail("is duplicate"));
        }
        executor.kind = lower(&executor.kind);
        if executor.kind.is_empty() {
            executor.kind = "builtin".into();
        }
        if executor.kind != "builtin" && executor.kind != "custom" {
            return Err(fail("kind is invalid"));
        }
        executor.display_name = executor.display_name.trim().into();
        executor.executable = executor.executable.trim().into();
        let custom = executor.kind == "custom";
        if custom && executor.executable.is_empty() {
            return Err(fail("executable is required"));
        }
        if custom
            && matches!(
                id.as_str(),
                "claude-code" | "codex-cli" | "gemini-cli" | "kiro-cli" | "cursor-agent"
            )
        {
            return Err(fail("id is reserved for a builtin executor"));
        }
        executor.priority = executor.priority.max(0);
        executor.probe_timeout_seconds = timeout(
            executor.probe_timeout_seconds,
            DEFAULT_PROBE_TIMEOUT,
            MAXIMUM_PROBE_TIMEOUT,
        );
        executor.execution_timeout_seconds = timeout(
            executor.execution_timeout_seconds,
            DEFAULT_EXECUTION_TIMEOUT,
            MAXIMUM_EXECUTION_TIMEOUT,
        );

        let mut names = Vec::new();
        for name in &executor.environment_variables {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !valid_environment_name(name) {
                return Err(fail(&format!(
                    ": environment variable name {name:?} is invalid"
                )));
            }
            names.push(name.to_string());
        }
        names.sort();
        names.dedup();
        executor.environment_variables = names;

        let mut options = BTreeMap::new();
        for (key, value) in &executor.options {
            let key = key.trim();
            if sensitive_option_key(key) {
                return Err(fail(&format!(
                    ": sensitive option {key:?} is not allowed; reference an environment variable name instead"
                )));
            }
            if !key.is_empty() {
                options.insert(key.to_string(), value.trim().to_string());
            }
        }
        executor.options = if custom {
            custom_options(&options).map_err(|reason| fail(&format!(": {reason}")))?
        } else {
            options
        };
        output.push(executor);
    }
    Ok(output)
}

fn custom_options(input: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    const FIELD_KEYS: [&str; 3] = ["finalField", "progressField", "errorField"];
    for (key, value) in input {
        if !matches!(
            key.as_str(),
            "arguments"
                | "versionArguments"
                | "stdinMode"
                | "outputMode"
                | "finalField"
                | "progressField"
                | "errorField"
                | "outputLimitBytes"
        ) {
            return Err(format!("custom option {key:?} is not supported"));
        }
        if SECRET_LITERAL.is_match(value) {
            return Err(format!(
                "custom option {key:?} contains a secret literal; use an environment variable name allowlist instead"
            ));
        }
    }
    let get = |key: &str| input.get(key).map(String::as_str).unwrap_or_default();

    let arguments = custom_arguments(get("arguments"), "arguments", true)?;
    let version_arguments = custom_arguments(get("versionArguments"), "versionArguments", false)?;
    if TEMPLATE_TOKENS
        .iter()
        .any(|token| arguments_contain(&version_arguments, token))
    {
        return Err("versionArguments cannot contain template variables".into());
    }
    let stdin_mode = match get("stdinMode").trim() {
        "" => "none",
        mode @ ("none" | "prompt") => mode,
        _ => return Err("stdinMode must be none or prompt".into()),
    };
    let output_mode = match get("outputMode").trim() {
        "" => "text",
        mode @ ("text" | "jsonl") => mode,
        _ => return Err("outputMode must be text or jsonl".into()),
    };
    for key in FIELD_KEYS {
        let valid_path = |path: &str| {
            path.split('.').all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
        };
        if !get(key).is_empty() && !valid_path(get(key)) {
            return Err(format!("{key} is invalid"));
        }
    }
    if output_mode == "jsonl" && get("finalField").is_empty() {
        return Err("finalField is required for jsonl output".into());
    }
    let output_limit = match get("outputLimitBytes") {
        "" => 1024 * 1024,
        value => value
            .parse::<i64>()
            .ok()
            .filter(|limit| (1..=MAXIMUM_OUTPUT_LIMIT).contains(limit))
            .ok_or_else(|| {
                format!("outputLimitBytes must be between 1 and {MAXIMUM_OUTPUT_LIMIT}")
            })?,
    };
    if stdin_mode != "prompt" && !arguments_contain(&arguments, "{{prompt}}") {
        return Err("arguments must contain {{prompt}} when stdinMode is none".into());
    }

    let mut output = BTreeMap::from([
        ("arguments".to_string(), arguments),
        ("stdinMode".to_string(), stdin_mode.to_string()),
        ("outputMode".to_string(), output_mode.to_string()),
        ("outputLimitBytes".to_string(), output_limit.to_string()),
    ]);
    if !version_arguments.is_empty() {
        output.insert("versionArguments".into(), version_arguments);
    }
    for key in FIELD_KEYS {
        if !get(key).is_empty() {
            output.insert(key.into(), get(key).into());
        }
    }
    Ok(output)
}

/// Validates a JSON string array and re-encodes it the way Go does.
fn custom_arguments(value: &str, option: &str, required: bool) -> Result<String, String> {
    if value.is_empty() {
        return if required {
            Err(format!(
                "{option} is required and must be a JSON string array"
            ))
        } else {
            Ok(String::new())
        };
    }
    let parsed: Option<Vec<Option<String>>> = serde_json::from_str(value)
        .map_err(|error| format!("{option} must be a JSON string array: {error}"))?;
    let Some(parsed) = parsed else {
        return Ok("null".into());
    };
    let arguments: Vec<String> = parsed.into_iter().map(Option::unwrap_or_default).collect();
    for argument in &arguments {
        if argument.contains('\0') {
            return Err(format!("{option} contains a NUL byte"));
        }
        check_template(argument).map_err(|reason| format!("{option}: {reason}"))?;
    }
    let encoded = serde_json::to_string(&arguments)
        .map_err(|error| format!("normalize {option}: {error}"))?;
    // These characters only occur inside strings, where Go escapes them.
    Ok(encoded
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

fn check_template(mut value: &str) -> Result<(), String> {
    const MALFORMED: &str = "template variable is malformed";
    loop {
        let Some(start) = value.find("{{") else {
            return if value.contains("}}") {
                Err(MALFORMED.into())
            } else {
                Ok(())
            };
        };
        let end = value[start + 2..].find("}}").ok_or(MALFORMED)? + start + 4;
        let token = &value[start..end];
        if !TEMPLATE_TOKENS.contains(&token) {
            return Err(format!("unknown template variable {token:?}"));
        }
        value = &value[end..];
    }
}

fn arguments_contain(encoded: &str, token: &str) -> bool {
    serde_json::from_str::<Option<Vec<String>>>(encoded)
        .ok()
        .flatten()
        .is_some_and(|arguments| arguments.iter().any(|a| a.contains(token)))
}

/// Option keys that look like they hold a credential.
fn sensitive_option_key(key: &str) -> bool {
    let compact: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if matches!(
        compact.as_str(),
        "accesskey"
            | "accesstoken"
            | "apikey"
            | "apitoken"
            | "authkey"
            | "authtoken"
            | "privatekey"
            | "refreshtoken"
            | "secretkey"
            | "sessionkey"
            | "sessiontoken"
    ) {
        return true;
    }
    option_key_words(key).iter().any(|word| {
        matches!(
            word.as_str(),
            "AUTH"
                | "COOKIE"
                | "CREDENTIAL"
                | "KEY"
                | "PASSWORD"
                | "PRIVATE"
                | "SECRET"
                | "SESSION"
                | "TOKEN"
        )
    })
}

/// Splits `apiKey`, `API_KEY` and `HTTPToken` style names into words.
fn option_key_words(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut words = vec![String::new()];
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            words.push(String::new());
            continue;
        }
        if index > 0 && c.is_ascii_uppercase() {
            let previous = chars[index - 1];
            let next_lower = chars.get(index + 1).is_some_and(char::is_ascii_lowercase);
            if previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase() && next_lower)
            {
                words.push(String::new());
            }
        }
        if let Some(word) = words.last_mut() {
            word.push(c.to_ascii_uppercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}
