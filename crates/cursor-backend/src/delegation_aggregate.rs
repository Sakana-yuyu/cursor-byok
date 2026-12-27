//! What a batch of delegated workers reports when it ends: the aggregate the
//! parent model reads and the finished Task card the client shows
//! (Go `delegation_multitask.go`).

use cursor_proto::agent::v1 as agent;
use serde_json::{Map, Value};

use crate::delegation_sanitize::sanitize_text;
use crate::delegation_scheduler::DEFAULT_MAX_CONCURRENCY;
use crate::model::go_json;
use crate::tool_result_replay::truncate_text;

const KIB: usize = 1024;

/// One worker as the parent model reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerResult {
    pub task_id: String,
    pub model_id: String,
    pub model_group_id: String,
    pub execution_mode: String,
    pub status: String,
    pub duration_ms: i64,
    pub output: String,
    pub error: String,
    pub tool_call_count: usize,
    pub supervision_status: String,
    pub supervision_round: i64,
    pub correction_count: i64,
    pub retry_count: i64,
    pub reassign_count: i64,
    pub escalated: bool,
    pub supervision_issue_code: String,
    pub supervision_reason: String,
}

impl WorkerResult {
    /// Serialized the way Go's struct tags lay it out: declared order, with
    /// the optional fields left out when empty.
    fn write(&self, out: &mut String) {
        let text = |out: &mut String, key: &str, value: &str| {
            out.push_str(&format!("\"{key}\":{}", go_json::quote(value, true)));
        };
        out.push('{');
        text(out, "task_id", &self.task_id);
        out.push(',');
        text(out, "model_id", &self.model_id);
        out.push(',');
        text(out, "model_group_id", &self.model_group_id);
        out.push(',');
        text(out, "execution_mode", &self.execution_mode);
        out.push(',');
        text(out, "status", &self.status);
        out.push_str(&format!(",\"duration_ms\":{}", self.duration_ms));
        let optional = |out: &mut String, key: &str, value: &str| {
            if !value.is_empty() {
                out.push(',');
                text(out, key, value);
            }
        };
        optional(out, "output", &self.output);
        optional(out, "error", &self.error);
        out.push_str(&format!(",\"tool_call_count\":{}", self.tool_call_count));
        optional(out, "supervision_status", &self.supervision_status);
        let number = |out: &mut String, key: &str, value: i64| {
            if value != 0 {
                out.push_str(&format!(",\"{key}\":{value}"));
            }
        };
        number(out, "supervision_round", self.supervision_round);
        number(out, "correction_count", self.correction_count);
        number(out, "retry_count", self.retry_count);
        number(out, "reassign_count", self.reassign_count);
        if self.escalated {
            out.push_str(",\"escalated\":true");
        }
        optional(out, "supervision_issue_code", &self.supervision_issue_code);
        optional(out, "supervision_reason", &self.supervision_reason);
        out.push('}');
    }

    fn read(value: &Value) -> Self {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let number = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        WorkerResult {
            task_id: text("task_id"),
            model_id: text("model_id"),
            model_group_id: text("model_group_id"),
            execution_mode: text("execution_mode"),
            status: text("status"),
            duration_ms: number("duration_ms"),
            output: text("output"),
            error: text("error"),
            tool_call_count: usize::try_from(number("tool_call_count")).unwrap_or(0),
            supervision_status: text("supervision_status"),
            supervision_round: number("supervision_round"),
            correction_count: number("correction_count"),
            retry_count: number("retry_count"),
            reassign_count: number("reassign_count"),
            escalated: value
                .get("escalated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            supervision_issue_code: text("supervision_issue_code"),
            supervision_reason: text("supervision_reason"),
        }
    }
}

/// How a whole batch ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AggregateResult {
    pub aggregate_id: String,
    pub status: String,
    pub error: String,
    pub succeeded: usize,
    pub failed: usize,
    pub canceled: usize,
    pub tasks: Vec<WorkerResult>,
}

impl AggregateResult {
    /// Reads a payload back; what is missing or mistyped stays empty.
    pub fn from_json(payload: &str) -> Self {
        let value: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let count = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0)
        };
        AggregateResult {
            aggregate_id: text("aggregate_id"),
            status: text("status"),
            error: text("error"),
            succeeded: count("succeeded"),
            failed: count("failed"),
            canceled: count("canceled"),
            tasks: value
                .get("tasks")
                .and_then(Value::as_array)
                .map(|tasks| tasks.iter().map(WorkerResult::read).collect())
                .unwrap_or_default(),
        }
    }

    /// The payload handed to the parent model as the Task's result.
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"aggregate_id\":{},\"status\":{}",
            go_json::quote(&self.aggregate_id, true),
            go_json::quote(&self.status, true)
        );
        if !self.error.is_empty() {
            out.push_str(&format!(",\"error\":{}", go_json::quote(&self.error, true)));
        }
        out.push_str(&format!(
            ",\"succeeded\":{},\"failed\":{},\"canceled\":{},\"tasks\":",
            self.succeeded, self.failed, self.canceled
        ));
        if self.tasks.is_empty() {
            out.push_str("null");
        } else {
            out.push('[');
            for (index, task) in self.tasks.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                task.write(&mut out);
            }
            out.push(']');
        }
        out.push('}');
        out
    }
}

/// A worker's task as the scheduler last saw it.
#[derive(Clone, Debug, Default)]
pub struct WorkerSnapshot {
    pub id: String,
    pub model_id: String,
    pub model_group_id: String,
    pub execution_mode: String,
    pub status: String,
    pub duration_ms: i64,
    pub output: String,
    pub error: String,
    pub tool_call_count: usize,
}

fn is_canceled(status: &str) -> bool {
    matches!(status, "canceled" | "timed_out")
}

/// Gathers a batch's workers into its aggregate. `snapshots` holds one entry
/// per submitted worker, `None` for one the scheduler no longer knows; the
/// output each may keep shrinks as the batch grows.
pub fn collect(
    aggregate_id: &str,
    snapshots: &[Option<WorkerSnapshot>],
    submission_errors: Vec<WorkerResult>,
) -> AggregateResult {
    let total = snapshots.len() + submission_errors.len();
    let output_limit = (48 * KIB).checked_div(total).unwrap_or(0);
    let mut result = AggregateResult {
        aggregate_id: aggregate_id.to_owned(),
        tasks: submission_errors,
        ..Default::default()
    };
    for snapshot in snapshots.iter().flatten() {
        let output = if output_limit >= 128 {
            truncate_text("Task", &snapshot.output, output_limit)
        } else {
            String::new()
        };
        result.tasks.push(WorkerResult {
            task_id: snapshot.id.clone(),
            model_id: snapshot.model_id.clone(),
            model_group_id: snapshot.model_group_id.clone(),
            execution_mode: snapshot.execution_mode.clone(),
            status: snapshot.status.clone(),
            duration_ms: snapshot.duration_ms,
            output,
            error: truncate_text("Task error", &snapshot.error, 2048),
            tool_call_count: snapshot.tool_call_count,
            ..Default::default()
        });
    }
    for worker in &result.tasks {
        match worker.status.as_str() {
            "completed" => result.succeeded += 1,
            status if is_canceled(status) => result.canceled += 1,
            _ => result.failed += 1,
        }
    }
    let count = result.tasks.len();
    result.status = if result.succeeded == count {
        "completed"
    } else if result.succeeded > 0 {
        "partial_success"
    } else if result.canceled == count {
        "canceled"
    } else {
        "failed"
    }
    .into();
    if result.status != "completed" {
        // The card reads only the top-level error, so the first failure's
        // reason is lifted up to it.
        if let Some(worker) = result.tasks.iter().find(|w| !w.error.trim().is_empty()) {
            result.error = sanitize_text(worker.error.trim(), "");
        }
        if result.error.is_empty() && result.failed > 0 {
            result.error = format!(
                "委派 worker 失败（{} 个），但未捕获到具体错误文本",
                result.failed
            );
        }
    }
    result
}

/// How long a task ran; nothing until it has both started and finished.
pub fn duration_ms(
    started: Option<tokio::time::Instant>,
    finished: Option<tokio::time::Instant>,
) -> i64 {
    match (started, finished) {
        (Some(started), Some(finished)) => {
            i64::try_from(finished.saturating_duration_since(started).as_millis())
                .unwrap_or(i64::MAX)
        }
        _ => 0,
    }
}

/// The identity the client's card for a delegated batch carries.
pub fn subagent_id(tool_call_id: &str) -> String {
    match tool_call_id.trim() {
        "" => "local-delegation:unknown".into(),
        id => format!("local-delegation:{id}"),
    }
}

/// The batch's results as the assistant steps the client lists in the card.
pub fn conversation_steps(tasks: &[WorkerResult]) -> Vec<agent::ConversationStep> {
    let step = |text: String| agent::ConversationStep {
        message: Some(agent::conversation_step::Message::AssistantMessage(
            agent::AssistantMessage {
                text,
                ..Default::default()
            },
        )),
    };
    let mut steps: Vec<_> = tasks
        .iter()
        .map(|task| {
            let status = match task.status.trim() {
                "" => "unknown",
                status => status,
            };
            let name = [
                task.model_id.trim(),
                task.model_group_id.trim(),
                task.task_id.trim(),
            ]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or("");
            let mut parts = vec![format!("[{status}] {name}")];
            if !task.output.trim().is_empty() {
                parts.push(task.output.trim().to_owned());
            }
            if !task.error.trim().is_empty() {
                parts.push(format!("错误：{}", task.error.trim()));
            }
            step(parts.join("\n"))
        })
        .collect();
    if steps.is_empty() {
        steps.push(step("委派任务已完成，但 worker 未返回可见摘要。".into()));
    }
    steps
}

fn text_of(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn subagent_type(name: &str) -> agent::SubagentType {
    use agent::subagent_type::Type;

    let kind = match name {
        "explore" => Type::Explore(Default::default()),
        "browser-use" | "browserUse" => Type::BrowserUse(Default::default()),
        "shell" => Type::Shell(Default::default()),
        "" => Type::Unspecified(Default::default()),
        name => Type::Custom(agent::SubagentTypeCustom { name: name.into() }),
    };
    agent::SubagentType { r#type: Some(kind) }
}

/// Go `strconv.ParseBool`.
fn parse_bool(text: &str) -> bool {
    matches!(text, "1" | "t" | "T" | "TRUE" | "true" | "True")
}

/// The Task arguments the model wrote, as the card shows them. Unreadable
/// arguments give an empty card.
pub(crate) fn task_args(raw: &str) -> agent::TaskArgs {
    let payload: Map<String, Value> = if raw.is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Option<Map<String, Value>>>(raw) {
            Ok(payload) => payload.unwrap_or_default(),
            Err(_) => return agent::TaskArgs::default(),
        }
    };
    // The first alias that is present wins, whatever it holds.
    let alias = |keys: &[&str]| keys.iter().find_map(|key| payload.get(*key));
    let optional = |value: String| (!value.is_empty()).then_some(value);
    let readonly = match alias(&["readonly", "readOnly"]) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => parse_bool(text.trim()),
        _ => false,
    };
    let attachments = match alias(&["attachments"]) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| text_of(Some(item)))
            .filter(|text| !text.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    agent::TaskArgs {
        description: text_of(alias(&["description"])),
        prompt: text_of(alias(&["prompt"])),
        subagent_type: Some(subagent_type(&text_of(alias(&[
            "subagent_type",
            "subagentType",
        ])))),
        attachments,
        mode: if readonly {
            agent::TaskMode::Plan
        } else {
            agent::TaskMode::Agent
        }
        .into(),
        model: optional(text_of(alias(&["model"]))),
        resume: optional(text_of(alias(&["resume"]))),
        agent_id: optional(text_of(alias(&["agent_id", "agentId"]))),
        ..Default::default()
    }
}

/// The finished Task card for a batch, built from its result payload. The
/// client shows the card as succeeded or failed by the result it carries, and
/// as cancelled when there is none.
pub fn completed_task_call(
    args_json: &str,
    result_payload: &str,
    agent_id: &str,
    duration_ms: u64,
) -> agent::ToolCall {
    use agent::task_result::Result as Outcome;

    let summary: Value = serde_json::from_str(result_payload).unwrap_or(Value::Null);
    let status = text_of(summary.get("status"));
    let agent_id = agent_id.trim();
    let result = if matches!(status.as_str(), "completed" | "partial_success") {
        let tasks = AggregateResult::from_json(result_payload).tasks;
        Outcome::Success(agent::TaskSuccess {
            conversation_steps: conversation_steps(&tasks),
            duration_ms: Some(duration_ms),
            agent_id: (!agent_id.is_empty()).then(|| agent_id.to_owned()),
            ..Default::default()
        })
    } else {
        let error = match text_of(summary.get("error")) {
            error if error.is_empty() => format!("delegated task {status}"),
            error => error,
        };
        Outcome::Error(agent::TaskError { error })
    };
    let mut args = task_args(args_json);
    if !agent_id.is_empty() {
        args.agent_id = Some(agent_id.to_owned());
    }
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::TaskToolCall(agent::TaskToolCall {
            args: Some(args),
            result: Some(agent::TaskResult {
                result: Some(result),
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// The Task arguments with the model replaced by the one a worker runs on.
/// Arguments that are not an object are kept as they were.
pub fn rewrite_worker_model(args_json: &str, model_id: &str) -> String {
    let decoded = if args_json.trim().is_empty() {
        Ok(Map::new())
    } else {
        serde_json::from_str::<Option<Map<String, Value>>>(args_json).map(Option::unwrap_or_default)
    };
    match decoded {
        Ok(mut args) => {
            args.insert("model".into(), Value::String(model_id.trim().to_owned()));
            go_json::encode(&Value::Object(args))
        }
        Err(_) => args_json.to_owned(),
    }
}

/// How many workers run at once; unset means the default.
pub fn normalized_concurrency(value: i64) -> usize {
    usize::try_from(value)
        .ok()
        .filter(|&value| value > 0)
        .unwrap_or(DEFAULT_MAX_CONCURRENCY)
}

/// A model the user picked for subagents, with the name the picker showed.
#[derive(Clone, Debug, Default)]
pub struct ModelDetail {
    pub model_id: String,
    pub display_model_id: String,
}

/// Whether the user's choice of subagent models includes `model_id`. No choice
/// means every model is allowed; a detail adds its other name when it matches.
pub fn model_selected(selected: &[String], details: &[ModelDetail], model_id: &str) -> bool {
    if selected.is_empty() {
        return true;
    }
    let mut chosen: std::collections::HashSet<String> = selected
        .iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();
    for detail in details {
        let canonical = detail.model_id.trim();
        let display = detail.display_model_id.trim();
        if chosen.contains(canonical) || chosen.contains(display) {
            if !canonical.is_empty() {
                chosen.insert(canonical.to_owned());
            }
            if !display.is_empty() {
                chosen.insert(display.to_owned());
            }
        }
    }
    chosen.contains(model_id.trim())
}
