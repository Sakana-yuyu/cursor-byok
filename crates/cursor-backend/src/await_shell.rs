//! `AwaitShell`: look at what a background shell has written, and say
//! whether it has finished or what it was waited for has shown up.
//!
//! The call returns at once with what there is. It does not wait, though
//! the model may be told the shell timed out.

use regex::Regex;

use crate::model::go_json;
use crate::readonly_shell::{decode_args_map, read_int64_arg, read_string};

/// How much of each stream one answer carries: the last of it.
pub const OUTPUT_LIMIT: usize = 16 * 1024;

const STATUS_UNKNOWN: &str = "unknown";

/// The states of a background shell that are final.
pub fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.trim(),
        "completed" | "rejected" | "permission_denied" | "transport_closed"
    )
}

/// What the call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub shell_id: String,
    pub task_id: String,
    pub block_until_ms: Option<i64>,
    pub pattern: String,
}

/// Read the arguments. `task_id` stands in for a missing `shell_id`, and a
/// negative wait is none.
pub fn decode_args(raw: &str) -> Result<Args, String> {
    let map = decode_args_map(raw)
        .map_err(|message| format!("decode AwaitShell args failed: {message}"))?;
    let text = |key: &str| read_string(&map, &[key]).trim().to_owned();
    let mut args = Args {
        shell_id: text("shell_id"),
        task_id: text("task_id"),
        block_until_ms: None,
        pattern: text("pattern"),
    };
    if args.shell_id.is_empty() {
        args.shell_id = args.task_id.clone();
    }
    if let Some(wait) = read_int64_arg(&map, &["block_until_ms"])? {
        args.block_until_ms = Some(wait.max(0));
    }
    if args.block_until_ms == Some(0) && args.shell_id.trim().is_empty() {
        return Err("AwaitShell shell_id is required when block_until_ms is 0".into());
    }
    Ok(args)
}

/// What the call carries to the client, for the card it draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientArgs {
    pub task_id: String,
    pub block_until_ms: Option<u32>,
    pub regex: Option<String>,
}

pub fn client_args(args: &Args) -> ClientArgs {
    let task = if args.shell_id.is_empty() {
        &args.task_id
    } else {
        &args.shell_id
    };
    let pattern = args.pattern.trim();
    ClientArgs {
        task_id: task.trim().to_owned(),
        block_until_ms: args
            .block_until_ms
            .map(|wait| u32::try_from(wait.max(0)).unwrap_or(wait as u32)),
        regex: (!pattern.is_empty()).then(|| pattern.to_owned()),
    }
}

/// What a background shell has kept.
#[derive(Clone, Debug, Default)]
pub struct Shell {
    pub status: String,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Where the last answer stopped, in each stream.
    pub await_stdout_offset: usize,
    pub await_stderr_offset: usize,
    /// Milliseconds since the epoch; `None` when never set.
    pub created_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
}

/// What the model is told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub shell_id: String,
    pub status: String,
    pub matched: bool,
    pub timed_out: bool,
    pub exit_code: Option<i64>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_offset: usize,
    pub stderr_offset: usize,
    pub runtime_ms: u64,
    pub output_length: u64,
    pub regex_requested: bool,
    pub regex_match: Option<String>,
    pub message: String,
}

impl Answer {
    /// The answer to a call that could not be read.
    pub fn error(message: &str) -> Self {
        Self {
            status: "error".into(),
            message: message.to_owned(),
            ..Self::default()
        }
    }

    /// The answer as the model gets it: JSON, in Go's field order, leaving
    /// out what is empty.
    pub fn to_json(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let field = |name: &str, value: String| format!("\"{name}\":{value}");
        if !self.shell_id.is_empty() {
            parts.push(field("shell_id", go_json::encode_str(&self.shell_id)));
        }
        parts.push(field("status", go_json::encode_str(&self.status)));
        parts.push(field("matched", self.matched.to_string()));
        parts.push(field("timed_out", self.timed_out.to_string()));
        if let Some(code) = self.exit_code {
            parts.push(field("exit_code", code.to_string()));
        }
        if !self.stdout.is_empty() {
            parts.push(field("stdout", encode_bytes(&self.stdout)));
        }
        if !self.stderr.is_empty() {
            parts.push(field("stderr", encode_bytes(&self.stderr)));
        }
        if self.stdout_offset != 0 {
            parts.push(field("stdout_offset", self.stdout_offset.to_string()));
        }
        if self.stderr_offset != 0 {
            parts.push(field("stderr_offset", self.stderr_offset.to_string()));
        }
        if self.runtime_ms != 0 {
            parts.push(field("runtime_ms", self.runtime_ms.to_string()));
        }
        if self.output_length != 0 {
            parts.push(field("output_length", self.output_length.to_string()));
        }
        if self.regex_requested {
            parts.push(field("regex_requested", "true".into()));
        }
        if let Some(text) = &self.regex_match {
            parts.push(field("regex_match", go_json::encode_str(text)));
        }
        if !self.message.is_empty() {
            parts.push(field("message", go_json::encode_str(&self.message)));
        }
        format!("{{{}}}", parts.join(","))
    }

    /// What the client's card is given.
    pub fn client_result(&self) -> ClientResult {
        let status = self.status.trim();
        if status == "error" || status == STATUS_UNKNOWN {
            let message = self.message.trim();
            return ClientResult::Error(if message.is_empty() {
                "unknown or expired shell_id".into()
            } else {
                message.to_owned()
            });
        }
        let progress = Progress {
            task_id: self.shell_id.trim().to_owned(),
            runtime_ms: self.runtime_ms,
            output_length: self.output_length,
            regex_requested: self.regex_requested,
            regex_match: self.regex_match.clone(),
        };
        if is_terminal_status(&self.status) || self.matched {
            ClientResult::Complete {
                progress,
                exit_code: self.exit_code.map(|code| code as i32),
            }
        } else {
            ClientResult::StillRunning(progress)
        }
    }
}

/// What a card shows of a shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub task_id: String,
    pub runtime_ms: u64,
    pub output_length: u64,
    pub regex_requested: bool,
    pub regex_match: Option<String>,
}

/// How the card ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientResult {
    Error(String),
    Complete {
        progress: Progress,
        exit_code: Option<i32>,
    },
    StillRunning(Progress),
}

/// Text as Go writes bytes that may not be text: what is not valid
/// becomes `�`, one for each byte.
fn encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for piece in pieces(bytes) {
        match piece {
            Piece::Text(text) => {
                let quoted = go_json::encode_str(text);
                out.push_str(&quoted[1..quoted.len() - 1]);
            }
            Piece::Invalid(count) => {
                for _ in 0..count {
                    out.push_str("\\ufffd");
                }
            }
        }
    }
    out.push('"');
    out
}

enum Piece<'a> {
    Text(&'a str),
    Invalid(usize),
}

fn pieces(mut bytes: &[u8]) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                out.push(Piece::Text(text));
                break;
            }
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                if !valid.is_empty() {
                    out.push(Piece::Text(std::str::from_utf8(valid).unwrap_or_default()));
                }
                let bad = error.error_len().unwrap_or(rest.len());
                out.push(Piece::Invalid(bad));
                bytes = &rest[bad..];
            }
        }
    }
    out
}

/// Bytes read as text the way Go reads them: each byte that is not part of
/// a letter is the replacement character.
pub fn lossy(bytes: &[u8]) -> String {
    let mut out = String::new();
    for piece in pieces(bytes) {
        match piece {
            Piece::Text(text) => out.push_str(text),
            Piece::Invalid(count) => out.extend(std::iter::repeat_n('\u{fffd}', count)),
        }
    }
    out
}

/// The last of an output, if it is longer than an answer may carry.
pub fn truncate_output(value: &[u8]) -> Vec<u8> {
    if value.len() <= OUTPUT_LIMIT {
        value.to_vec()
    } else {
        value[value.len() - OUTPUT_LIMIT..].to_vec()
    }
}

/// An offset kept inside the output it points into.
pub fn clamp_offset(offset: i64, length: usize) -> usize {
    if offset < 0 {
        0
    } else {
        usize::try_from(offset).map_or(length, |offset| offset.min(length))
    }
}

/// The time a shell has run, in milliseconds. `now_ms` stands in for the
/// end of one that has not finished.
pub fn runtime_ms(created_at_ms: Option<i64>, completed_at_ms: Option<i64>, now_ms: i64) -> u64 {
    let Some(created) = created_at_ms else {
        return 0;
    };
    let end = completed_at_ms.unwrap_or(now_ms);
    if end < created {
        0
    } else {
        (end - created) as u64
    }
}

/// Whether the pattern shows up in the output, and what matched. The error
/// is the pattern's own; its wording is the regex library's.
pub fn pattern_matched(pattern: &str, output: &str) -> Result<(bool, Option<String>), String> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Ok((false, None));
    }
    let regex = Regex::new(&format!("(?m){pattern}"))
        .map_err(|error| format!("invalid AwaitShell pattern: {error}"))?;
    match regex.find(output) {
        Some(found) if !found.as_str().is_empty() => Ok((true, Some(found.as_str().to_owned()))),
        _ => Ok((false, None)),
    }
}

/// Answer a call. `shell` is what is kept for the id, if anything is; the
/// offsets in it move to the end of what is returned.
pub fn snapshot(args: &Args, shell: Option<&mut Shell>, now_ms: i64) -> Answer {
    let block_until_ms = args.block_until_ms.unwrap_or(30_000);
    let shell_id = args.shell_id.trim();
    if shell_id.is_empty() {
        return Answer {
            status: "waited".into(),
            message: format!("waited {block_until_ms}ms"),
            ..Answer::default()
        };
    }
    let Some(shell) = shell else {
        return Answer {
            shell_id: shell_id.to_owned(),
            status: STATUS_UNKNOWN.into(),
            message: "unknown or expired shell_id".into(),
            ..Answer::default()
        };
    };
    let stdout_start = clamp_offset(shell.await_stdout_offset as i64, shell.stdout.len());
    let stderr_start = clamp_offset(shell.await_stderr_offset as i64, shell.stderr.len());
    let stdout = shell.stdout[stdout_start..].to_vec();
    let stderr = shell.stderr[stderr_start..].to_vec();
    let (stdout_end, stderr_end) = (shell.stdout.len(), shell.stderr.len());
    shell.await_stdout_offset = stdout_end;
    shell.await_stderr_offset = stderr_end;
    let status = match shell.status.trim() {
        "" => STATUS_UNKNOWN.to_owned(),
        status => status.to_owned(),
    };
    let mut combined = shell.stdout.clone();
    combined.push(b'\n');
    combined.extend_from_slice(&shell.stderr);
    let combined_text = lossy(&combined);
    let (matched, regex_match, message) = match pattern_matched(&args.pattern, &combined_text) {
        Ok((matched, text)) => (matched, text, String::new()),
        Err(message) => (false, None, message),
    };
    let timed_out = block_until_ms > 0 && !matched && !is_terminal_status(&status);
    Answer {
        shell_id: shell_id.to_owned(),
        status,
        matched,
        timed_out,
        exit_code: shell.exit_code.map(i64::from),
        stdout: truncate_output(&stdout),
        stderr: truncate_output(&stderr),
        stdout_offset: stdout_end,
        stderr_offset: stderr_end,
        runtime_ms: runtime_ms(shell.created_at_ms, shell.completed_at_ms, now_ms),
        output_length: combined.len() as u64,
        regex_requested: !args.pattern.trim().is_empty(),
        regex_match,
        message,
    }
}
