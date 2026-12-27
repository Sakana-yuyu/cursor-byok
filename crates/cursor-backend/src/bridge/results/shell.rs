//! The `Shell` tool answers as a stream: output as it is produced, then one
//! event that ends it. The output so far is held in [`PendingExec`].

use cursor_proto::agent::v1 as agent;

use agent::shell_stream::Event;

use super::super::PendingExec;
use super::super::args::{self, Args};
use super::{Applied, Card, truncate_middle};

/// Most of each stream that is replayed to the model.
const STREAM: usize = 16 * 1024;
const DEFAULT_TIMEOUT: i32 = 30_000;

/// What the call asked for, as the finished card shows it. Unusable arguments
/// show as absent, one by one.
struct Call {
    args: agent::ShellArgs,
}

impl Call {
    fn new(args: &Args, tool_call_id: &str) -> Self {
        let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
        let timeout = match args::int64(args, &["block_until_ms", "blockUntilMS"]) {
            Ok(Some(wait)) => i32::try_from(wait)
                .ok()
                .filter(|&wait| wait >= 0)
                .unwrap_or(DEFAULT_TIMEOUT),
            _ => DEFAULT_TIMEOUT,
        };
        let description = text(&["description"]);
        Self {
            args: agent::ShellArgs {
                command: text(&["command"]),
                working_directory: text(&["working_directory", "workingDirectory"]),
                timeout,
                tool_call_id: tool_call_id.into(),
                description: (!description.is_empty()).then_some(description),
                ..Default::default()
            },
        }
    }

    fn card(
        self,
        result: agent::shell_result::Result,
        is_background: Option<bool>,
        pid: Option<u32>,
    ) -> Card {
        let description = self.args.description.clone();
        Card::ShellToolCall(agent::ShellToolCall {
            args: Some(self.args),
            result: Some(agent::ShellResult {
                is_background,
                pid,
                result: Some(result),
                ..Default::default()
            }),
            description,
        })
    }
}

/// Both streams, capped together, for showing as one.
fn interleaved(stdout: &str, stderr: &str) -> Option<String> {
    let combined = match (stdout, stderr) {
        ("", "") => return None,
        ("", only) | (only, "") => only.to_string(),
        (out, err) => {
            let gap = if out.ends_with('\n') { "" } else { "\n" };
            format!("{out}{gap}{err}")
        }
    };
    Some(truncate_middle(
        "Shell interleaved output",
        &combined,
        STREAM * 2,
    ))
}

fn out_of_memory(oom: Option<&agent::ShellOomKill>) -> Option<String> {
    use agent::shell_oom_kill::Kind;

    let oom = oom?;
    let limit = match oom.memory_limit_bytes {
        0 => String::new(),
        bytes => format!(" (memory limit {} MiB)", bytes / (1024 * 1024)),
    };
    match Kind::try_from(oom.kind) {
        Ok(Kind::CommandKilled) => Some(format!(
            "[The command was killed by the out-of-memory killer{limit}. Reduce memory usage or process the data in smaller batches.]"
        )),
        Ok(Kind::CommandFailed) => Some(format!(
            "[The command failed because it ran out of memory{limit}. Reduce memory usage or process the data in smaller batches.]"
        )),
        Ok(Kind::Unconfirmed) => Some(format!(
            "[The command may have been terminated for running out of memory{limit}.]"
        )),
        _ => None,
    }
}

/// The command ran to an end.
fn exited(call: Call, pending: &PendingExec, exit: &agent::ShellStreamExit) -> (String, Card) {
    let stdout = truncate_middle("Shell stdout", &pending.stdout, STREAM);
    let stderr = truncate_middle("Shell stderr", &pending.stderr, STREAM);

    let mut sections = Vec::new();
    let (out, err) = (stdout.trim(), stderr.trim());
    if !out.is_empty() {
        sections.push(out.to_string());
    }
    if !err.is_empty() {
        sections.push(if out.is_empty() {
            err.to_string()
        } else {
            format!("<stderr>\n{err}\n</stderr>")
        });
    }
    let oom = out_of_memory(exit.oom_kill.as_ref());
    let payload = if sections.is_empty() {
        let mut summary = format!(
            "shell exited with code={} cwd={}",
            exit.code,
            exit.cwd.trim()
        );
        if let Some(oom) = oom {
            summary.push('\n');
            summary.push_str(&oom);
        }
        summary
    } else {
        sections.extend(oom);
        sections.join("\n\n")
    };

    let command = call.args.command.clone();
    let directory = call.args.working_directory.clone();
    let output = interleaved(&stdout, &stderr);
    let code = exit.code as i32;
    let result = if exit.code == 0 {
        let cwd = exit.cwd.trim();
        agent::shell_result::Result::Success(agent::ShellSuccess {
            command,
            working_directory: if cwd.is_empty() {
                directory
            } else {
                cwd.into()
            },
            exit_code: code,
            stdout,
            stderr,
            interleaved_output: output,
            output_location: exit.output_location.clone(),
            execution_time: exit.local_execution_time_ms.unwrap_or_default(),
            local_execution_time_ms: exit.local_execution_time_ms,
            ..Default::default()
        })
    } else {
        agent::shell_result::Result::Failure(agent::ShellFailure {
            command,
            working_directory: directory,
            exit_code: code,
            stdout,
            stderr,
            interleaved_output: output,
            aborted: exit.aborted,
            abort_reason: exit.abort_reason,
            local_execution_time_ms: exit.local_execution_time_ms,
            output_location: exit.output_location.clone(),
            ..Default::default()
        })
    };
    (payload, call.card(result, Some(false), None))
}

/// The command was left running.
fn backgrounded(call: Call, event: &agent::ShellStreamBackgrounded) -> Card {
    let directory = match event.working_directory.trim() {
        "" => call.args.working_directory.clone(),
        directory => directory.into(),
    };
    let success = agent::ShellSuccess {
        command: call.args.command.clone(),
        working_directory: directory,
        shell_id: Some(event.shell_id),
        pid: event.pid.filter(|&pid| pid != 0),
        ms_to_wait: event.ms_to_wait,
        ..Default::default()
    };
    call.card(
        agent::shell_result::Result::Success(success),
        Some(true),
        Some(event.pid.unwrap_or_default()),
    )
}

/// One event of the stream.
pub(super) fn apply(args: &Args, pending: &PendingExec, stream: &agent::ShellStream) -> Applied {
    use agent::shell_output_delta_update::Event as Delta;

    let delta = |event| Some(agent::ShellOutputDeltaUpdate { event: Some(event) });
    let call = || Call::new(args, &pending.tool_call_id);
    let finished = |payload: String, card: Option<Card>| Applied {
        payload,
        call: card.map(super::tool_call),
        terminal: true,
        ..Default::default()
    };
    match &stream.event {
        Some(Event::Stdout(out)) => Applied {
            payload: out.data.clone(),
            output_delta: delta(Delta::Stdout(out.clone())),
            ..Default::default()
        },
        Some(Event::Stderr(err)) => Applied {
            payload: err.data.clone(),
            output_delta: delta(Delta::Stderr(err.clone())),
            ..Default::default()
        },
        Some(Event::Start(start)) => Applied {
            output_delta: delta(Delta::Start(start.clone())),
            ..Default::default()
        },
        Some(Event::Exit(exit)) => {
            let (payload, card) = exited(call(), pending, exit);
            Applied {
                output_delta: delta(Delta::Exit(exit.clone())),
                ..finished(payload, Some(card))
            }
        }
        Some(Event::Rejected(rejected)) => finished(
            format!("shell rejected: {}", rejected.reason.trim()),
            Some(call().card(
                agent::shell_result::Result::Rejected(rejected.clone()),
                None,
                None,
            )),
        ),
        Some(Event::PermissionDenied(denied)) => finished(
            format!("shell permission denied: {}", denied.error.trim()),
            Some(call().card(
                agent::shell_result::Result::PermissionDenied(denied.clone()),
                None,
                None,
            )),
        ),
        Some(Event::Backgrounded(event)) => finished(
            format!("shell backgrounded: {}", event.shell_id),
            Some(backgrounded(call(), event)),
        ),
        Some(Event::SandboxUnsupported(unsupported)) => {
            let or = |text: &str, fallback: &str| match text.trim() {
                "" => fallback.to_string(),
                text => text.to_string(),
            };
            finished(
                format!(
                    "shell sandbox policy unsupported on this host: {} (policy={})",
                    or(&unsupported.reason, "unknown reason"),
                    or(&unsupported.sandbox_policy_type, "unknown")
                ),
                None,
            )
        }
        // Side information ahead of the output; the command is still to come.
        Some(Event::HookContext(context)) => Applied {
            hook_contexts: context.hook_additional_contexts.clone(),
            ..Default::default()
        },
        // An event this version does not know ends nothing.
        _ => Applied::default(),
    }
}
