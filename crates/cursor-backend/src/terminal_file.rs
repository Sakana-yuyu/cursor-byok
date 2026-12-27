//! What a terminal file says about a background shell, and how that
//! settles into what the runtime already knows of it.
//!
//! Cursor writes one `<id>.txt` per terminal: a block of `key: value` lines
//! fenced by `---`, then the output, then optionally a closing block that
//! carries `exit_code` / `ended_at`.

use std::path::{Path, PathBuf};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// What one terminal file holds. Times are milliseconds since the epoch;
/// `None` is "not written", which Go keeps as the zero time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub pid: Option<u32>,
    pub command: String,
    pub cwd: String,
    pub started_at_ms: Option<i64>,
    pub output: String,
    pub exit_code: Option<i32>,
    pub ended_at_ms: Option<i64>,
}

/// The path of a shell's terminal file inside `folder`; `None` unless the
/// folder is absolute and the id is a number that fits `u32`.
pub fn file_path(folder: &str, shell_id: &str) -> Option<PathBuf> {
    let folder = folder.trim();
    if folder.is_empty() || !Path::new(folder).is_absolute() {
        return None;
    }
    let id = parse_u32(shell_id.trim())?;
    Some(Path::new(folder).join(format!("{id}.txt")))
}

/// Read a terminal file. `None` when it is missing or empty.
pub fn read(folder: &str, shell_id: &str) -> Option<Snapshot> {
    let path = file_path(folder, shell_id)?;
    let data = std::fs::read(path).ok()?;
    if data.is_empty() {
        return None;
    }
    Some(parse(&String::from_utf8_lossy(&data)))
}

pub fn parse(raw: &str) -> Snapshot {
    let text = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let separators: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim() == "---")
        .map(|(index, _)| index)
        .collect();
    let mut snapshot = Snapshot::default();
    let mut start = 0;
    if separators.len() >= 2 {
        read_metadata(&lines[separators[0] + 1..separators[1]], &mut snapshot);
        start = separators[1] + 1;
    }
    let mut end = lines.len();
    // The last block that says how the shell ended wins; look from the back.
    for index in (1..separators.len().saturating_sub(1)).rev() {
        let block = &lines[separators[index] + 1..separators[index + 1]];
        if has_key(block, "exit_code") || has_key(block, "ended_at") {
            read_metadata(block, &mut snapshot);
            end = separators[index];
            break;
        }
    }
    if start < end {
        let output = lines[start..end].join("\n");
        snapshot.output = output.strip_suffix('\n').unwrap_or(&output).to_string();
    }
    snapshot
}

fn has_key(lines: &[&str], key: &str) -> bool {
    lines
        .iter()
        .any(|line| line.split_once(':').is_some_and(|(k, _)| k.trim() == key))
}

fn read_metadata(lines: &[&str], snapshot: &mut Snapshot) {
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = metadata_value(value);
        match key.trim() {
            "pid" => {
                if let Some(pid) = parse_u32(&value) {
                    snapshot.pid = Some(pid);
                }
            }
            "cwd" => snapshot.cwd = value,
            "command" => snapshot.command = value,
            "started_at" => snapshot.started_at_ms = parse_time_ms(&value),
            "exit_code" => {
                if let Ok(code) = value.parse::<i32>() {
                    snapshot.exit_code = Some(code);
                }
            }
            "ended_at" => snapshot.ended_at_ms = parse_time_ms(&value),
            _ => {}
        }
    }
}

/// Go's `ParseUint(value, 10, 32)`: digits only, no sign.
fn parse_u32(value: &str) -> Option<u32> {
    if value.starts_with('+') {
        return None;
    }
    value.parse().ok()
}

/// A value, with the quoting of a Go string literal taken off when it has any.
fn metadata_value(value: &str) -> String {
    let trimmed = value.trim();
    unquote(trimmed).unwrap_or_else(|| trimmed.to_string())
}

/// An RFC 3339 time as milliseconds; `None` when it does not parse or is
/// Go's zero time (0001-01-01T00:00:00Z).
pub fn parse_time_ms(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    // Go insists on an upper-case `T` and `Z`; the time crate does not.
    if trimmed.contains(['t', 'z']) {
        return None;
    }
    let parsed = OffsetDateTime::parse(trimmed, &Rfc3339).ok()?;
    let seconds = parsed.unix_timestamp();
    if seconds == -62_135_596_800 && parsed.nanosecond() == 0 {
        return None;
    }
    Some(seconds * 1000 + i64::from(parsed.nanosecond() / 1_000_000))
}

/// Go's `strconv.Unquote`. The bytes it yields may not be UTF-8 (`\xff`);
/// each stray byte reads as one U+FFFD, the way Go's JSON writes it.
pub fn unquote(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let quote = chars.next()?;
    if !matches!(quote, '"' | '\'' | '`') || text.len() < 2 || !text.ends_with(quote) {
        return None;
    }
    let inner = &text[1..text.len() - 1];
    if quote == '`' {
        if inner.contains('`') {
            return None;
        }
        return Some(inner.replace('\r', ""));
    }
    let mut out: Vec<u8> = Vec::new();
    let mut count = 0;
    let mut rest = inner;
    while !rest.is_empty() {
        let (piece, tail) = unquote_char(rest, quote)?;
        match piece {
            Piece::Rune(c) => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            Piece::Byte(b) => out.push(b),
        }
        count += 1;
        rest = tail;
    }
    if quote == '\'' && count != 1 {
        return None;
    }
    Some(lossy_per_byte(&out))
}

enum Piece {
    Rune(char),
    Byte(u8),
}

fn unquote_char(text: &str, quote: char) -> Option<(Piece, &str)> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if c == quote {
        return None;
    }
    if c != '\\' {
        return Some((Piece::Rune(c), chars.as_str()));
    }
    let escape = chars.next()?;
    let rest = chars.as_str();
    let simple = |value: char| Some((Piece::Rune(value), rest));
    match escape {
        'a' => simple('\u{7}'),
        'b' => simple('\u{8}'),
        'f' => simple('\u{c}'),
        'n' => simple('\n'),
        'r' => simple('\r'),
        't' => simple('\t'),
        'v' => simple('\u{b}'),
        '\\' => simple('\\'),
        '\'' if quote == '\'' => simple('\''),
        '"' if quote == '"' => simple('"'),
        'x' | 'u' | 'U' => {
            let digits = match escape {
                'x' => 2,
                'u' => 4,
                _ => 8,
            };
            let hex = rest.get(..digits)?;
            if !hex.chars().all(|d| d.is_ascii_hexdigit()) {
                return None;
            }
            let value = u32::from_str_radix(hex, 16).ok()?;
            let tail = &rest[digits..];
            if escape == 'x' {
                Some((Piece::Byte(value as u8), tail))
            } else {
                Some((Piece::Rune(char::from_u32(value)?), tail))
            }
        }
        '0'..='7' => {
            let octal = text.get(1..4)?;
            if !octal.chars().all(|d| ('0'..='7').contains(&d)) {
                return None;
            }
            let value = u32::from_str_radix(octal, 8).ok()?;
            if value > 255 {
                return None;
            }
            Some((Piece::Byte(value as u8), &text[4..]))
        }
        _ => None,
    }
}

pub(crate) fn lossy_per_byte(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(error) => {
                let good = error.valid_up_to();
                out.push_str(std::str::from_utf8(&rest[..good]).unwrap_or(""));
                out.push('\u{fffd}');
                rest = &rest[good + 1..];
            }
        }
    }
    out
}

/// What the runtime keeps of a background shell, the part a terminal file
/// can fill in. Times are milliseconds; `None` is unset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub command: String,
    pub working_directory: String,
    pub pid: Option<u32>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub created_at_ms: Option<i64>,
    pub last_activity_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
}

fn is_terminal_status(status: &str) -> bool {
    crate::await_shell::is_terminal_status(status)
}

/// Settle what a terminal file says into the shell's state. A shell the
/// runtime had not heard of starts out `running`. Gaps are filled; nothing the
/// runtime already knows is overwritten, except that a file which records an
/// exit completes a shell that was still going.
pub fn refresh(state: Option<State>, snapshot: &Snapshot, now_ms: i64) -> State {
    let started = snapshot.started_at_ms.unwrap_or(now_ms);
    let mut state = state.unwrap_or_else(|| State {
        status: "running".to_string(),
        created_at_ms: Some(started),
        ..State::default()
    });
    if state.command.is_empty() {
        state.command = snapshot.command.clone();
    }
    if state.working_directory.is_empty() {
        state.working_directory = snapshot.cwd.clone();
    }
    if state.pid.is_none() {
        state.pid = snapshot.pid;
    }
    if state.created_at_ms.is_none() {
        state.created_at_ms = Some(started);
    }
    if state.stdout.is_empty() && state.stderr.is_empty() && !snapshot.output.is_empty() {
        state.stdout = snapshot.output.clone();
        if !is_terminal_status(&state.status) {
            state.status = "running".to_string();
        }
        state.last_activity_ms = Some(now_ms);
    }
    if !is_terminal_status(&state.status)
        && let Some(code) = snapshot.exit_code
    {
        state.exit_code = Some(code);
        state.status = "completed".to_string();
        let done = snapshot.ended_at_ms.unwrap_or(now_ms);
        state.completed_at_ms = Some(done);
        state.last_activity_ms = Some(done);
    }
    if state.status.trim().is_empty() {
        state.status = "backgrounded".to_string();
    }
    if state.last_activity_ms.is_none() {
        state.last_activity_ms = Some(now_ms);
    }
    state
}
