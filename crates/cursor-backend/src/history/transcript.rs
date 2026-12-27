//! The conversation as Cursor's own agent transcript (Go `backend/forwarder`:
//! `transcript_adapter.go`). `context.json` stays the source of truth; the
//! transcript is a JSONL file Cursor reads from the folder the client named.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use cursor_proto::agent::v1::{ShellOutputNotificationConfig, ToolCall, UserMessage};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use super::{ConversationFile, HistoryEntry, Metadata, transcripts_folder};
use crate::model::go_json;
use crate::model::types::Message;
use crate::prompt::tool_call_descriptor;

const CONTEXT_TAGS: [&str; 23] = [
    "user_info",
    "project_layout",
    "rules",
    "always_applied_workspace_rules",
    "agent_requestable_workspace_rules",
    "user_rules",
    "agent_skills",
    "available_skills",
    "cloud_instructions",
    "cloud_task_instructions",
    "open_and_recently_viewed_files",
    "system_reminder",
    "system-reminder",
    "mcp_instructions",
    "mcp_file_system",
    "mcp_file_system_servers",
    "git_status",
    "agent_transcripts",
    "cursor_rules_context",
    "attached_files",
    "system_notification",
    "task_notification",
    "agent_notification",
];

/// A tag whose whole block is dropped from what the user said.
struct ContextTag {
    open: String,
    block: Regex,
}

static CONTEXT_TAG_BLOCKS: LazyLock<Vec<ContextTag>> = LazyLock::new(|| {
    CONTEXT_TAGS
        .iter()
        .map(|tag| {
            let tag_name = regex::escape(tag);
            ContextTag {
                open: format!("<{}", tag.to_lowercase()),
                // Go's `\s` is ASCII and has no vertical tab.
                block: Regex::new(&format!(
                    r"(?is)<{tag_name}(?:[\t\n\f\r ][^>]*)?>.*?</{tag_name}>"
                ))
                .expect("context tag pattern"),
            }
        })
        .collect()
});

static THINKING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:think|thinking)>.*?</(?:think|thinking)>").expect("thinking pattern")
});

static BLANK_LINES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n{3,}").expect("blank lines pattern"));

/// Why the transcript could not be written.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    #[error("{0}")]
    Decode(String),
    #[error("invalid agent transcripts folder")]
    Folder,
    #[error(transparent)]
    Id(#[from] super::StoreError),
}

/// One line of the transcript, before it is written.
#[derive(Default)]
struct Line {
    role: String,
    message: Option<Vec<Content>>,
    kind: String,
    status: String,
    error: String,
}

enum Content {
    Text(String),
    ToolUse { name: String, input: Value },
}

impl Line {
    fn text(role: &str, text: String) -> Self {
        Self {
            role: role.trim().to_owned(),
            message: Some(vec![Content::Text(text)]),
            ..Self::default()
        }
    }

    fn ended(status: &str, error: String) -> Self {
        Self {
            kind: "turn_ended".into(),
            status: status.into(),
            error,
            ..Self::default()
        }
    }

    /// Go's `json.Encoder` with HTML escaping off.
    fn write(&self, output: &mut String) {
        let mut fields: Vec<String> = Vec::new();
        let quote = |text: &str| go_json::quote(text, false);
        if !self.role.is_empty() {
            fields.push(format!(r#""role":{}"#, quote(&self.role)));
        }
        if let Some(contents) = &self.message {
            let items: Vec<String> = contents
                .iter()
                .map(|content| match content {
                    Content::Text(text) => format!(r#"{{"type":"text","text":{}}}"#, quote(text)),
                    Content::ToolUse { name, input } => {
                        let mut item = format!(r#"{{"type":"tool_use","name":{}"#, quote(name));
                        // A nil interface is left out; an empty object is not.
                        if !input.is_null() {
                            item.push_str(&format!(
                                r#","input":{}"#,
                                go_json::encode_unescaped(input)
                            ));
                        }
                        item.push('}');
                        item
                    }
                })
                .collect();
            fields.push(format!(r#""message":{{"content":[{}]}}"#, items.join(",")));
        }
        for (key, value) in [
            ("type", &self.kind),
            ("status", &self.status),
            ("error", &self.error),
        ] {
            if !value.is_empty() {
                fields.push(format!(r#""{key}":{}"#, quote(value)));
            }
        }
        output.push('{');
        output.push_str(&fields.join(","));
        output.push_str("}\n");
    }
}

/// The transcript of a conversation; empty when there is nothing to say. The
/// turn still going has no end line unless `include_latest_status`.
pub fn project(
    conversation: &ConversationFile,
    include_latest_status: bool,
) -> Result<Vec<u8>, TranscriptError> {
    let entries = &conversation.entries;
    let last_turn = entries
        .iter()
        .map(|entry| entry.turn_seq)
        .max()
        .unwrap_or(0);
    let mut lines: Vec<Line> = Vec::with_capacity(entries.len());
    let mut turn = 0;
    let mut ending: Option<Line> = None;
    let flush = |turn: i64, ending: &mut Option<Line>, lines: &mut Vec<Line>| {
        let pending = ending.take();
        if include_latest_status || turn < last_turn {
            lines.extend(pending);
        }
    };
    for entry in entries {
        if entry.turn_seq > 0 && entry.turn_seq != turn {
            flush(turn, &mut ending, &mut lines);
            turn = entry.turn_seq;
        }
        lines.extend(project_entry(entry)?);
        if let Some(status) = turn_status(entry) {
            ending = Some(status);
        }
    }
    flush(turn, &mut ending, &mut lines);
    let mut output = String::new();
    for line in &lines {
        line.write(&mut output);
    }
    Ok(output.into_bytes())
}

fn project_entry(entry: &HistoryEntry) -> Result<Option<Line>, TranscriptError> {
    let payload = entry.payload.as_ref().map_or("", |payload| payload.get());
    let failed = |what: &str, error: String| {
        TranscriptError::Decode(format!("decode transcript {what}: {error}"))
    };
    match entry.kind.trim() {
        "user_message" => {
            let message: UserMessage =
                decode_proto(payload).map_err(|error| failed("user_message", error))?;
            let text = clean_user_text(&message.text);
            Ok((!text.is_empty()).then(|| Line::text("user", text)))
        }
        "assistant_text" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Payload {
                text: String,
                reasoning_content: String,
            }
            let payload: Payload =
                payload_of(payload).map_err(|error| failed("assistant_text", error))?;
            let text = clean_assistant_text(&payload.text);
            let content = join(&text, payload.reasoning_content.trim());
            Ok((!content.is_empty()).then(|| Line::text("assistant", content)))
        }
        "tool_call" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Payload {
                tool_call_id: String,
                reasoning_content: String,
                tool_call: Option<Box<serde_json::value::RawValue>>,
            }
            let payload: Payload =
                payload_of(payload).map_err(|error| failed("tool_call", error))?;
            let raw = payload.tool_call.as_ref().map_or("", |raw| raw.get());
            let call: ToolCall =
                upgraded_tool_call(raw).map_err(|error| failed("tool_call payload", error))?;
            let id = first_non_empty(&payload.tool_call_id, &entry.tool_call_id);
            let Some(described) = tool_call_descriptor(&id, &call) else {
                return Ok(None);
            };
            let function = &described.tool_calls[0].function;
            let mut content = Vec::new();
            let thinking = payload.reasoning_content.trim();
            if !thinking.is_empty() {
                content.push(Content::Text(thinking.to_owned()));
            }
            content.push(Content::ToolUse {
                name: function.name.trim().to_owned(),
                input: tool_input(&function.arguments),
            });
            Ok(Some(Line {
                role: "assistant".into(),
                message: Some(content),
                ..Line::default()
            }))
        }
        "model_message" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Payload {
                message: Message,
            }
            let payload: Payload =
                payload_of(payload).map_err(|error| failed("model_message", error))?;
            Ok(model_message(&payload.message))
        }
        _ => Ok(None),
    }
}

/// A payload as Go's `json.Unmarshal` reads one: `null` leaves the default.
fn payload_of<T: Default + for<'de> Deserialize<'de>>(payload: &str) -> Result<T, String> {
    let payload = payload.trim();
    if payload == "null" {
        return Ok(T::default());
    }
    // serde would read a short array as the fields of a struct; Go does not.
    if !payload.starts_with('{') {
        return Err("expected an object".into());
    }
    serde_json::from_str(payload).map_err(|error| error.to_string())
}

/// A protobuf message from its JSON mapping, as `protojson.Unmarshal` reads it.
pub(crate) fn decode_proto<M: prost::Message + prost::Name + Default>(
    json: &str,
) -> Result<M, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    cursor_proto::from_json(value).map_err(|error| error.to_string())
}

/// `decode_proto` with protojson's duplicate-key rejection: a name given
/// twice in one object is an error rather than last-wins.
pub(crate) fn decode_proto_strict<M: prost::Message + prost::Name + Default>(
    json: &str,
) -> Result<M, String> {
    let value = strict(json)?;
    cursor_proto::from_json(value).map_err(|error| error.to_string())
}

/// A stored tool call, with a shell output notification kept as protobuf bytes
/// turned back into the message it stands for.
pub(crate) fn upgraded_tool_call(json: &str) -> Result<ToolCall, String> {
    let mut value = strict(json)?;
    upgrade_notification(&mut value);
    cursor_proto::from_json(value).map_err(|error| error.to_string())
}

/// JSON as `protojson` reads it: a name given twice in one object is an error,
/// where `serde_json` would keep the last.
fn strict(json: &str) -> Result<Value, String> {
    use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

    struct Strict;

    impl<'de> DeserializeSeed<'de> for Strict {
        type Value = Value;

        fn deserialize<D: de::Deserializer<'de>>(self, input: D) -> Result<Value, D::Error> {
            input.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Strict {
        type Value = Value;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("JSON")
        }

        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
            Ok(Value::from(value))
        }

        fn visit_str<E>(self, value: &str) -> Result<Value, E> {
            Ok(value.into())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let mut items = Vec::new();
            while let Some(item) = seq.next_element_seed(Strict)? {
                items.push(item);
            }
            Ok(Value::Array(items))
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut object = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                let value = map.next_value_seed(Strict)?;
                if object.insert(key.clone(), value).is_some() {
                    return Err(de::Error::custom(format!("duplicate field {key}")));
                }
            }
            Ok(Value::Object(object))
        }
    }

    // `json` is a whole value the payload it came from already vouched for.
    Strict
        .deserialize(&mut serde_json::Deserializer::from_str(json))
        .map_err(|error| error.to_string())
}

/// The member of `object` that goes by one of `names`. One that goes by two
/// is not an issue here: `protojson` refuses the call either way.
fn only_member<'a>(object: &'a mut Value, names: &[&str]) -> Option<&'a mut Value> {
    let object = object.as_object_mut()?;
    let name = names.iter().find(|name| object.contains_key(**name))?;
    object.get_mut(*name)
}

fn upgrade_notification(call: &mut Value) {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    use prost::Message as _;

    let notification = only_member(call, &["shellToolCall", "shell_tool_call"])
        .and_then(|shell| only_member(shell, &["args"]))
        .and_then(|args| only_member(args, &["outputNotification", "output_notification"]));
    let Some(notification) = notification else {
        return;
    };
    let Some(encoded) = notification.as_str() else {
        return;
    };
    let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(encoded).ok());
    let config = bytes.and_then(|bytes| ShellOutputNotificationConfig::decode(&bytes[..]).ok());
    if let Some(json) = config.and_then(|config| cursor_proto::to_json(&config).ok()) {
        *notification = json;
    }
}

fn model_message(message: &Message) -> Option<Line> {
    let role = message.role.trim();
    if matches!(role, "" | "system" | "tool") {
        return None;
    }
    let mut texts: Vec<String> = Vec::new();
    let text = message.content.trim();
    if !text.is_empty() {
        texts.push(text.to_owned());
    }
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" => {
                let text = part.text.trim();
                if !text.is_empty() {
                    texts.push(text.to_owned());
                }
            }
            "image" => texts.push("[Image]".into()),
            _ => {}
        }
    }
    let thinking = message.reasoning_content.trim();
    if !thinking.is_empty() {
        texts.push(thinking.to_owned());
    }
    let mut content = Vec::new();
    if !texts.is_empty() {
        let text = texts.join("\n\n");
        let text = match role {
            "user" => clean_user_text(&text),
            "assistant" => clean_assistant_text(&text),
            _ => text,
        };
        if !text.is_empty() {
            content.push(Content::Text(text));
        }
    }
    for call in &message.tool_calls {
        let name = call.function.name.trim();
        if !name.is_empty() {
            content.push(Content::ToolUse {
                name: name.to_owned(),
                input: tool_input(&call.function.arguments),
            });
        }
    }
    (!content.is_empty()).then(|| Line {
        role: role.to_owned(),
        message: Some(content),
        ..Line::default()
    })
}

/// What a call was given: its JSON if the arguments are JSON, else the text.
fn tool_input(arguments: &str) -> Value {
    let arguments = arguments.trim();
    if arguments.is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_str(arguments).unwrap_or_else(|_| Value::String(arguments.to_owned()))
}

/// The line that ends the turn this entry says how it ended, if it does.
fn turn_status(entry: &HistoryEntry) -> Option<Line> {
    if entry.kind.trim() != "metadata" || entry.turn_seq <= 0 {
        return None;
    }
    let metadata: Metadata = entry.payload_as()?;
    let first = |keys: [&str; 2], fallback: &str| {
        keys.iter()
            .map(|key| metadata.text(key))
            .find(|text| !text.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    match metadata.kind.trim() {
        "turn_completed" => Some(Line::ended("success", String::new())),
        "provider_error" | "failed" => Some(Line::ended(
            "error",
            first(["error", "message"], "Request failed"),
        )),
        "control" => match metadata.text("status") {
            "canceled" => Some(Line::ended(
                "aborted",
                first(["reason", "message"], "User aborted request"),
            )),
            super::INTERRUPTED => Some(Line::ended(
                "aborted",
                format!(
                    "Interrupted: {}",
                    first(
                        ["reason", "message"],
                        "local assistant interrupted the turn"
                    )
                ),
            )),
            _ => None,
        },
        _ => None,
    }
}

fn clean_user_text(text: &str) -> String {
    let mut cleaned = text.to_owned();
    let lower = cleaned.to_lowercase();
    for tag in CONTEXT_TAG_BLOCKS.iter() {
        // Most text has none of the tags; skip the scan then. (`lower` is not
        // refreshed: a tag that is gone only costs a scan that finds nothing.)
        if !lower.contains(&tag.open) {
            continue;
        }
        let next = tag.block.replace_all(&cleaned, "");
        if next != cleaned {
            cleaned = next.into_owned();
        }
    }
    collapse_blank_lines(&cleaned)
}

fn clean_assistant_text(text: &str) -> String {
    collapse_blank_lines(&THINKING.replace_all(text, ""))
}

fn collapse_blank_lines(text: &str) -> String {
    BLANK_LINES.replace_all(text, "\n\n").trim().to_owned()
}

fn join(text: &str, thinking: &str) -> String {
    [text.trim(), thinking.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn first_non_empty(first: &str, second: &str) -> String {
    [first, second]
        .into_iter()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Where the transcript of a conversation lives.
pub fn path(folder: &str, conversation_id: &str) -> Result<PathBuf, TranscriptError> {
    let folder = transcripts_folder(folder);
    if folder.is_empty() {
        return Err(TranscriptError::Folder);
    }
    let id = super::store::validate(conversation_id)?;
    Ok(Path::new(&folder).join(id).join(format!("{id}.jsonl")))
}

/// A line of a transcript as Go reads one: a field of the wrong type makes the
/// whole line unreadable.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Ended {
    role: Option<String>,
    message: Option<ReadMessage>,
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReadMessage {
    content: Option<Vec<Option<ReadContent>>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReadContent {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    name: Option<String>,
    input: Option<Value>,
}

/// A line as Go reads it. Bytes that are not UTF-8 become U+FFFD there.
fn read_line(line: &[u8]) -> Option<Ended> {
    payload_of(&String::from_utf8_lossy(line)).ok()
}

fn trimmed(line: &[u8]) -> &[u8] {
    match std::str::from_utf8(line) {
        Ok(text) => text.trim().as_bytes(),
        Err(_) => line.trim_ascii(),
    }
}

fn ended_count(data: &[u8]) -> usize {
    data.split(|byte| *byte == b'\n')
        .map(trimmed)
        .filter(|line| !line.is_empty())
        .filter_map(read_line)
        .filter(|line| line.kind.as_deref() == Some("turn_ended"))
        .count()
}

/// Cursor may append the end of a turn to the file itself. If the file has
/// more of them than the projection, the last one is kept.
pub fn keep_appended_turn_end(path: &Path, projected: Vec<u8>) -> Vec<u8> {
    let Ok(existing) = std::fs::read(path) else {
        return projected;
    };
    let Some(last) = existing
        .split(|byte| *byte == b'\n')
        .map(trimmed)
        .rfind(|line| !line.is_empty())
    else {
        return projected;
    };
    match read_line(last) {
        Some(line) if line.kind.as_deref() == Some("turn_ended") => {}
        _ => return projected,
    }
    if ended_count(&existing) <= ended_count(&projected) {
        return projected;
    }
    let mut result = projected;
    if result.last().is_some_and(|byte| *byte != b'\n') {
        result.push(b'\n');
    }
    result.extend_from_slice(last);
    result.push(b'\n');
    result
}

/// Writes the transcript of `conversation` into `folder`, if there is one to
/// write.
pub(super) fn sync(
    conversation_id: &str,
    conversation: &ConversationFile,
    folder: &str,
    include_latest_status: bool,
) -> Result<(), TranscriptError> {
    let path = path(folder, conversation_id)?;
    let data = project(conversation, include_latest_status)?;
    if data.is_empty() {
        return Ok(());
    }
    let data = keep_appended_turn_end(&path, data);
    if let Some(parent) = path.parent() {
        super::store::create_private_directory(parent).map_err(|error| {
            TranscriptError::Decode(format!("create transcript directory: {error}"))
        })?;
    }
    super::store::write_atomic(&path, &data)?;
    Ok(())
}
