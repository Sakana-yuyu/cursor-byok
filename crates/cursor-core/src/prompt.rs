//! The Rust port of `prompt/`.
//!
//! Go embeds the static prompt/tools tree via `//go:embed`; the port embeds the
//! same paths with `include_str!`. Mode is the Go `Mode` string type, validated
//! against the six supported values before any asset read.

use serde_json::Value;

const MODE_ASK: &str = "ask";
const MODE_PLAN: &str = "plan";
const MODE_AGENT: &str = "agent";
const MODE_DEBUG: &str = "debug";
const MODE_MULTITASK: &str = "multitask";
const MODE_SUBAGENT: &str = "subagent";

const FAKE_MODEL_ID_PLACEHOLDER: &str = "{{FAKE_MODEL_ID}}";

// The embedded assets, keyed the same as `prompt/embed.go`'s //go:embed list.
const COMMON_PREFIX: &str = include_str!("../../../prompt/common_prefix.md");
const ASK_PROMPT: &str = include_str!("../../../prompt/ask/prompt.md");
const ASK_TOOLS: &str = include_str!("../../../prompt/ask/tools.json");
const PLAN_PROMPT: &str = include_str!("../../../prompt/plan/prompt.md");
const PLAN_REMINDER: &str = include_str!("../../../prompt/plan/system_reminder.txt");
const PLAN_TOOLS: &str = include_str!("../../../prompt/plan/tools.json");
const AGENT_PROMPT: &str = include_str!("../../../prompt/agent/prompt.md");
const AGENT_TOOLS: &str = include_str!("../../../prompt/agent/tools.json");
const DEBUG_PROMPT: &str = include_str!("../../../prompt/debug/prompt.md");
const DEBUG_TOOLS: &str = include_str!("../../../prompt/debug/tools.json");
const DEBUG_REMINDER_INITIAL: &str =
    include_str!("../../../prompt/debug/system_reminder_initial.txt");
const DEBUG_REMINDER_CONTINUING: &str =
    include_str!("../../../prompt/debug/system_reminder_continuing.txt");
const MULTITASK_PROMPT: &str = include_str!("../../../prompt/multitask/prompt.md");
const MULTITASK_TOOLS: &str = include_str!("../../../prompt/multitask/tools.json");
const SUBAGENT_PROMPT: &str = include_str!("../../../prompt/subagent/prompt.md");
const SUBAGENT_TOOLS: &str = include_str!("../../../prompt/subagent/tools.json");
const COMPACTION_PROMPT: &str = include_str!("../../../prompt/compaction/prompt.md");
const COMMIT_PROMPT: &str = include_str!("../../../prompt/commit/prompt.md");

/// Decode the `mode` argument (Go `Mode` ~ string) from the JSON value.
fn mode_str(mode: &Value) -> Result<String, String> {
    match mode {
        Value::String(s) => Ok(s.clone()),
        Value::Null => Ok(String::new()),
        other => Err(format!("invalid mode value: {other}")),
    }
}

/// `normalizeMode`: only the six supported modes are accepted.
fn normalize_mode(mode: &str) -> Result<&'static str, String> {
    match mode {
        MODE_ASK => Ok(MODE_ASK),
        MODE_PLAN => Ok(MODE_PLAN),
        MODE_AGENT => Ok(MODE_AGENT),
        MODE_DEBUG => Ok(MODE_DEBUG),
        MODE_MULTITASK => Ok(MODE_MULTITASK),
        MODE_SUBAGENT => Ok(MODE_SUBAGENT),
        other => Err(format!("unsupported prompt mode: {other:?}")),
    }
}

/// Port of `PromptPath` (`prompt/embed.go:43`).
pub fn prompt_path(mode: Value) -> Result<String, String> {
    let m = normalize_mode(&mode_str(&mode)?)?;
    Ok(format!("{m}/prompt.md"))
}

/// Port of `ToolsPath` (`prompt/embed.go:52`).
pub fn tools_path(mode: Value) -> Result<String, String> {
    let m = normalize_mode(&mode_str(&mode)?)?;
    Ok(format!("{m}/tools.json"))
}

fn prompt_text(mode: &str) -> &'static str {
    match mode {
        MODE_ASK => ASK_PROMPT,
        MODE_PLAN => PLAN_PROMPT,
        MODE_AGENT => AGENT_PROMPT,
        MODE_DEBUG => DEBUG_PROMPT,
        MODE_MULTITASK => MULTITASK_PROMPT,
        MODE_SUBAGENT => SUBAGENT_PROMPT,
        _ => "",
    }
}

fn tools_text(mode: &str) -> &'static str {
    match mode {
        MODE_ASK => ASK_TOOLS,
        MODE_PLAN => PLAN_TOOLS,
        MODE_AGENT => AGENT_TOOLS,
        MODE_DEBUG => DEBUG_TOOLS,
        MODE_MULTITASK => MULTITASK_TOOLS,
        MODE_SUBAGENT => SUBAGENT_TOOLS,
        _ => "",
    }
}

/// Port of `ReadPrompt` (`prompt/embed.go:61`): subagent/debug modes have no
/// common prefix; the others are `common_prefix + "\n\n" + prompt`.
pub fn read_prompt(mode: Value) -> Result<String, String> {
    let m = normalize_mode(&mode_str(&mode)?)?;
    let body = prompt_text(m);
    if m == MODE_SUBAGENT || m == MODE_DEBUG {
        Ok(body.to_string())
    } else {
        Ok(format!("{COMMON_PREFIX}\n\n{body}"))
    }
}

/// Port of `MustReadPrompt` (`prompt/embed.go:86`): panics on error.
pub fn must_read_prompt(mode: Value) -> Result<String, String> {
    match read_prompt(mode) {
        Ok(s) => Ok(s),
        // INFALLIBLE: the Go original calls panic(err) here too (MustReadPrompt
        // panics on an unsupported mode); the recorded cases capture that panic.
        Err(e) => panic!("{e}"),
    }
}

/// Port of `ReadTools` (`prompt/embed.go:95`): raw JSON bytes.
pub fn read_tools(mode: Value) -> Result<Vec<i64>, String> {
    let m = normalize_mode(&mode_str(&mode)?)?;
    Ok(tools_text(m)
        .as_bytes()
        .iter()
        .map(|b| i64::from(*b))
        .collect())
}

/// Port of `MustReadTools` (`prompt/embed.go:108`): panics on error.
pub fn must_read_tools(mode: Value) -> Result<Vec<i64>, String> {
    match read_tools(mode) {
        Ok(b) => Ok(b),
        // INFALLIBLE: the Go original calls panic(err) here too (MustReadTools
        // panics on an unsupported mode); the recorded cases capture that panic.
        Err(e) => panic!("{e}"),
    }
}

/// Port of `ReadDebugSystemReminder` (`prompt/embed.go:117`): trimmed text.
pub fn read_debug_system_reminder(initial: bool) -> Result<String, String> {
    let text = if initial {
        DEBUG_REMINDER_INITIAL
    } else {
        DEBUG_REMINDER_CONTINUING
    };
    Ok(text.trim().to_string())
}

/// Port of `MustReadDebugSystemReminder` (`prompt/embed.go:130`).
pub fn must_read_debug_system_reminder(initial: bool) -> Result<String, String> {
    match read_debug_system_reminder(initial) {
        Ok(s) => Ok(s),
        Err(e) => panic!("{e}"),
    }
}

/// Port of `ReadPlanSystemReminder` (`prompt/embed.go:139`): trimmed text.
pub fn read_plan_system_reminder() -> Result<String, String> {
    Ok(PLAN_REMINDER.trim().to_string())
}

/// Port of `MustReadPlanSystemReminder` (`prompt/embed.go:149`).
pub fn must_read_plan_system_reminder() -> Result<String, String> {
    match read_plan_system_reminder() {
        Ok(s) => Ok(s),
        Err(e) => panic!("{e}"),
    }
}

/// Port of `ReadCompactionPrompt` (`prompt/embed.go:158`): trimmed text.
pub fn read_compaction_prompt() -> Result<String, String> {
    Ok(COMPACTION_PROMPT.trim().to_string())
}

/// Port of `MustReadCompactionPrompt` (`prompt/embed.go:168`).
pub fn must_read_compaction_prompt() -> Result<String, String> {
    match read_compaction_prompt() {
        Ok(s) => Ok(s),
        Err(e) => panic!("{e}"),
    }
}

/// Port of `ReadCommitPrompt` (`prompt/embed.go:177`): trimmed text.
pub fn read_commit_prompt() -> Result<String, String> {
    Ok(COMMIT_PROMPT.trim().to_string())
}

/// Port of `MustReadCommitPrompt` (`prompt/embed.go:187`).
pub fn must_read_commit_prompt() -> Result<String, String> {
    match read_commit_prompt() {
        Ok(s) => Ok(s),
        Err(e) => panic!("{e}"),
    }
}

/// Port of `RenderPromptTemplate` (`prompt/render.go:8`): replaces every
/// `{{FAKE_MODEL_ID}}` with the trimmed model name, defaulting to `当前请求模型`.
pub fn render_prompt_template(text: String, model_name: String) -> Result<String, String> {
    let trimmed = model_name.trim();
    let replacement = if trimmed.is_empty() {
        "当前请求模型"
    } else {
        trimmed
    };
    Ok(text.replace(FAKE_MODEL_ID_PLACEHOLDER, replacement))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_for_each_mode() {
        assert_eq!(prompt_path(json!("ask")).unwrap(), "ask/prompt.md");
        assert_eq!(tools_path(json!("plan")).unwrap(), "plan/tools.json");
        assert!(prompt_path(json!("bogus")).is_err());
    }

    #[test]
    fn prompt_prefixed_except_leaf_modes() {
        let ask = read_prompt(json!("ask")).unwrap();
        assert!(ask.starts_with(COMMON_PREFIX.trim_end()));
        let sub = read_prompt(json!("subagent")).unwrap();
        assert!(!sub.starts_with(COMMON_PREFIX.trim_end()));
    }

    #[test]
    fn render_replaces_placeholder_and_defaults() {
        assert_eq!(
            render_prompt_template("use {{FAKE_MODEL_ID}} now".into(), " gpt-5 ".into()).unwrap(),
            "use gpt-5 now"
        );
        assert_eq!(
            render_prompt_template("{{FAKE_MODEL_ID}}".into(), "  ".into()).unwrap(),
            "当前请求模型"
        );
    }

    #[test]
    fn tools_round_trip_bytes() {
        let bytes = read_tools(json!("agent")).unwrap();
        let text: String = bytes.iter().map(|b| *b as u8 as char).collect();
        assert!(text.trim_start().starts_with('{') || text.trim_start().starts_with('['));
    }
}
