//! What compaction writes into the history, and which turns it covers (Go
//! `compaction_algorithms.go`, `compaction_entries.go`): the candidate turns
//! with one line per step, the entries that replace the history, and the
//! fallback summary used when no model writes one.
//!
//! Left out: the runtime state entry (plan text, plans and to-dos), which
//! needs the structured-state projection. The caller hands it in ready made.

use std::collections::HashSet;

use cursor_proto::DESCRIPTORS;
use cursor_proto::agent::v1 as agent;
use prost::Message as _;
use prost_reflect::{DynamicMessage, ReflectMessage, Value as Reflected};
use serde_json::{Value, json, value::RawValue};

use crate::delegated_compaction::estimate_text;
use crate::go_decode::{Kind, decode_struct, members};
use crate::history::transcript::upgraded_tool_call;
use crate::history::{ConversationFile, HistoryEntry};
use crate::model::go_json;
use crate::shell_circuit::lower;
use crate::tool_result_replay::{compact_edit, truncate_text as truncate_replay_text};

/// The longest summary text, in characters.
pub const SUMMARY_MAX_CHARS: usize = 12_000;
/// The longest line a turn adds to the summary input, in characters.
pub const TURN_SNIPPET_MAX_CHARS: usize = 900;
/// How long a tool result may be in the current turn that is kept.
pub const PRESERVED_TOOL_RESULT_LIMIT_BYTES: usize = 16 * 1024;
/// Where the summary prompt comes from.
pub const REQUEST_SOURCE_PROMPT_ASSET: &str = "prompt_asset";

const MAX_TOKENS_WHEN_UNKNOWN: u32 = 64_000;

/// One turn as it is told to the summarizer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnSummary {
    pub user_text: String,
    pub steps: Vec<String>,
}

/// A past turn that could be compacted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateTurn {
    pub summary: TurnSummary,
    pub replay_count: i32,
    pub estimated_tokens: i64,
}

/// What a compaction in progress knows (the fields of Go's
/// `PendingCompaction` that these functions read).
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub trigger: String,
    pub context_tokens: i64,
    pub context_window_size: i64,
    pub reserve_tokens: i64,
    pub messages_to_compact: i32,
    pub compact_turn_count: i32,
    pub existing_summary: String,
    pub compacted_turns: Vec<TurnSummary>,
    pub manual_instruction: String,
    pub request_source: String,
    pub current_turn_seq: i64,
    pub current_request_id: String,
    pub preserve_current_turn_inputs: bool,
    pub hook_message: String,
    pub summary_model_call_id: String,
    pub context_usage_percent: f64,
    pub message_count: i32,
    pub is_first_compaction: bool,
    pub current_user_text: String,
}

/// The text without surrounding space, cut to `max_chars` characters with
/// `...` after it.
pub fn truncate_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    match trimmed.char_indices().nth(max_chars) {
        None => trimmed.to_owned(),
        Some((end, _)) => format!("{}...", &trimmed[..end]),
    }
}

fn is_summary_kind(kind: &str) -> bool {
    matches!(kind.trim(), "compaction_summary" | "compacted_summary")
}

fn raw_text(entry: &HistoryEntry) -> &str {
    entry.payload.as_ref().map_or("", |raw| raw.get())
}

// ---------------------------------------------------------------- payloads

const RESULT_TEXTS: [&str; 9] = [
    "tool_call_id",
    "tool_name",
    "arguments",
    "result_text",
    "reasoning_content",
    "reasoning_signature",
    "reasoning_signature_source",
    "reasoning_item_id",
    "reasoning_status",
];
const PROVIDER_TEXTS: [&str; 3] = ["provider_item_id", "provider_call_id", "provider_status"];

/// A tool result entry's payload as Go's struct holds it.
#[derive(Default)]
struct ToolResult {
    texts: std::collections::HashMap<&'static str, String>,
    reasoning_summary: Option<String>,
    tool_call: Option<String>,
}

impl ToolResult {
    fn text(&self, field: &str) -> String {
        self.texts.get(field).cloned().unwrap_or_default()
    }

    fn set(&mut self, field: &'static str, value: String) {
        self.texts.insert(field, value);
    }
}

/// The raw members of `fields` (a repeated or differently cased name counts
/// as the field; the last wins), `null` as the four bytes.
fn raw_members(text: &str, fields: &[&'static str]) -> Vec<Option<String>> {
    let mut found: Vec<Option<String>> = vec![None; fields.len()];
    for (name, raw) in members(text) {
        let name = lower(&name);
        if let Some(index) = fields.iter().position(|field| *field == name) {
            found[index] = Some(raw.get().to_owned());
        }
    }
    found
}

/// Whether a tool result carries the call it answers: `None` where Go's
/// decoding of the payload fails.
pub(crate) fn result_has_tool_call(entry: &HistoryEntry) -> Option<bool> {
    read_tool_result(entry).map(|result| result.tool_call.is_some_and(|raw| !raw.is_empty()))
}

fn read_tool_result(entry: &HistoryEntry) -> Option<ToolResult> {
    let text = entry.payload.as_ref()?.get();
    let mut kinds: Vec<(&'static str, Kind)> =
        RESULT_TEXTS.iter().map(|f| (*f, Kind::Text)).collect();
    kinds.extend(PROVIDER_TEXTS.iter().map(|f| (*f, Kind::Text)));
    let decoded = decode_struct(text, "", "toolResultEntryPayload", &kinds);
    if decoded.error.is_some() {
        return None;
    }
    let mut result = ToolResult::default();
    for (field, value) in decoded.texts {
        result.texts.insert(field, value);
    }
    let [summary, call] =
        <[Option<String>; 2]>::try_from(raw_members(text, &["reasoning_summary", "tool_call"]))
            .ok()?;
    result.reasoning_summary = summary;
    result.tool_call = call;
    Some(result)
}

/// Go writes the struct back with its fields in this order, leaving out what
/// is empty.
fn write_tool_result(payload: &ToolResult) -> String {
    let mut out = String::from("{");
    let mut first = true;
    let mut put = |key: &str, value: String| {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&format!("\"{key}\":{value}"));
    };
    let text = |field: &str| payload.text(field);
    put("tool_call_id", go_json::encode_str(&text("tool_call_id")));
    put("tool_name", go_json::encode_str(&text("tool_name")));
    let optional = [
        "arguments",
        "result_text",
        "reasoning_content",
        "reasoning_signature",
        "reasoning_signature_source",
        "reasoning_item_id",
        "reasoning_status",
    ];
    for field in optional {
        if !text(field).is_empty() {
            put(field, go_json::encode_str(&text(field)));
        }
    }
    if let Some(summary) = &payload.reasoning_summary {
        put("reasoning_summary", compact_raw(summary));
    }
    for field in PROVIDER_TEXTS {
        if !text(field).is_empty() {
            put(field, go_json::encode_str(&text(field)));
        }
    }
    if let Some(call) = &payload.tool_call {
        put("tool_call", compact_raw(call));
    }
    out.push('}');
    out
}

/// Raw JSON without the space between tokens, with `<`, `>` and `&` escaped
/// (Go's `json.Marshal` of a `RawMessage`).
fn compact_raw(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_string {
            match ch {
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                _ => out.push(ch),
            }
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !matches!(ch, ' ' | '\t' | '\n' | '\r') {
            out.push(ch);
        }
    }
    out
}

/// The text fields of a payload, or `None` where Go's decoding fails.
fn read_texts(
    entry: &HistoryEntry,
    name: &str,
    fields: &[&'static str],
) -> Option<std::collections::HashMap<&'static str, String>> {
    let text = entry.payload.as_ref()?.get();
    let kinds: Vec<(&'static str, Kind)> = fields.iter().map(|f| (*f, Kind::Text)).collect();
    let decoded = decode_struct(text, "", name, &kinds);
    decoded.error.is_none().then_some(decoded.texts)
}

fn field(texts: &std::collections::HashMap<&'static str, String>, name: &str) -> String {
    texts.get(name).cloned().unwrap_or_default()
}

// ------------------------------------------------------------- tool shapes

struct Shape {
    tool_name: String,
    result_json: String,
}

fn child_json(selected: &DynamicMessage, name: &str) -> String {
    let Some(field) = selected.descriptor().get_field_by_name(name) else {
        return String::new();
    };
    if !selected.has_field(&field) {
        return String::new();
    }
    match selected.get_field(&field).as_ref() {
        Reflected::Message(child) => serde_json::to_string(child)
            .map(|text| text.trim().to_owned())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn shape(call: &agent::ToolCall) -> Option<Shape> {
    let descriptor = DESCRIPTORS.get_message_by_name("agent.v1.ToolCall")?;
    let dynamic =
        DynamicMessage::decode(descriptor.clone(), call.encode_to_vec().as_slice()).ok()?;
    let oneof = descriptor.oneofs().find(|oneof| oneof.name() == "tool")?;
    let field = oneof.fields().find(|field| dynamic.has_field(field))?;
    let value = dynamic.get_field(&field);
    let selected = value.as_message()?;
    let args = child_json(selected, "args");
    let result = child_json(selected, "result");
    let name = canonical_tool_name(field.name(), selected.descriptor().name(), &args, &result);
    (!name.is_empty()).then_some(Shape {
        tool_name: name,
        result_json: result,
    })
}

fn canonical_tool_name(field: &str, message: &str, args: &str, result: &str) -> String {
    match field.trim() {
        "mcp_tool_call" => return "CallMcpTool".into(),
        "read_mcp_resource_tool_call" => return "FetchMcpResource".into(),
        "update_todos_tool_call" => return "TodoWrite".into(),
        "read_todos_tool_call" => return "ReadTodos".into(),
        "sem_search_tool_call" => return "SemanticSearch".into(),
        "edit_tool_call" => return edit_tool_name(args, result).into(),
        _ => {}
    }
    let message = message.trim();
    message
        .strip_suffix("ToolCall")
        .unwrap_or(message)
        .trim()
        .to_owned()
}

fn is_blank_json(text: &str) -> bool {
    matches!(text, "" | "{}" | "null")
}

fn edit_tool_name(args: &str, result: &str) -> &'static str {
    if result_looks_structured(result) {
        return "Edit";
    }
    if args_indicate_write(args) {
        return "Write";
    }
    "Edit"
}

fn args_indicate_write(args: &str) -> bool {
    let args = args.trim();
    if is_blank_json(args) {
        return false;
    }
    match serde_json::from_str::<Value>(args) {
        Ok(Value::Object(map)) => {
            map.contains_key("stream_content") || map.contains_key("streamContent")
        }
        _ => false,
    }
}

fn result_looks_structured(result: &str) -> bool {
    let result = result.trim();
    if is_blank_json(result) {
        return false;
    }
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(result) else {
        return false;
    };
    let Some(Value::Object(success)) = map.get("success") else {
        return false;
    };
    [
        "beforeFullFileContent",
        "before_full_file_content",
        "diffString",
        "diff_string",
    ]
    .iter()
    .any(|key| success.contains_key(*key))
}

// -------------------------------------------------------------- candidates

fn user_text(entry: &HistoryEntry) -> String {
    let Some(raw) = entry.payload.as_ref() else {
        return String::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(raw.get()) else {
        return String::new();
    };
    match cursor_proto::from_json::<agent::UserMessage>(value) {
        Ok(message) => truncate_text(&message.text, TURN_SNIPPET_MAX_CHARS / 3),
        Err(_) => String::new(),
    }
}

fn assistant_step(entry: &HistoryEntry) -> String {
    let Some(texts) = read_texts(
        entry,
        "assistantTextPayload",
        &["text", "reasoning_content"],
    ) else {
        return String::new();
    };
    let text = truncate_text(&field(&texts, "text"), TURN_SNIPPET_MAX_CHARS / 3);
    if !text.is_empty() {
        return format!("assistant={text}");
    }
    let thinking = truncate_text(
        &field(&texts, "reasoning_content"),
        TURN_SNIPPET_MAX_CHARS / 4,
    );
    if !thinking.is_empty() {
        return format!("thinking={thinking}");
    }
    String::new()
}

fn tool_call_step(entry: &HistoryEntry) -> String {
    let Some(texts) = read_texts(entry, "toolCallEntryPayload", &["tool_name"]) else {
        return String::new();
    };
    let name = field(&texts, "tool_name");
    let name = match name.trim() {
        "" => "tool_call",
        name => name,
    };
    format!("{name}=called")
}

fn tool_result_step(entry: &HistoryEntry) -> String {
    let Some(payload) = read_tool_result(entry) else {
        return String::new();
    };
    if let Some(call) = payload.tool_call.as_deref().filter(|call| !call.is_empty())
        && let Some(shape) = upgraded_tool_call(call).ok().as_ref().and_then(shape)
        && !shape.tool_name.is_empty()
    {
        let detail = truncate_text(&shape.result_json, TURN_SNIPPET_MAX_CHARS / 3);
        return format!("{}={detail}", shape.tool_name);
    }
    let name = payload.text("tool_name");
    let name = match name.trim() {
        "" => "tool_result",
        name => name,
    };
    let result = truncate_text(&payload.text("result_text"), TURN_SNIPPET_MAX_CHARS / 3);
    if result.is_empty() {
        format!("{name}=completed")
    } else {
        format!("{name}={result}")
    }
}

fn turn_candidate(entries: &[&HistoryEntry]) -> Option<CandidateTurn> {
    let mut summary = TurnSummary::default();
    let mut replay_count = 0;
    let mut estimated_tokens = 0;
    for entry in entries {
        let step = match entry.kind.trim() {
            "user_message" => {
                if summary.user_text.trim().is_empty() {
                    summary.user_text = user_text(entry);
                }
                String::new()
            }
            "assistant_text" => assistant_step(entry),
            "tool_call" => tool_call_step(entry),
            "tool_result" => tool_result_step(entry),
            _ => continue,
        };
        if !step.is_empty() {
            summary.steps.push(step);
        }
        replay_count += 1;
        estimated_tokens += estimate_text(raw_text(entry));
    }
    if replay_count <= 0 || (summary.user_text.trim().is_empty() && summary.steps.is_empty()) {
        return None;
    }
    Some(CandidateTurn {
        summary,
        replay_count,
        estimated_tokens,
    })
}

/// The past turns, oldest first, that compaction could cover: every turn but
/// the current one, without the summaries already written.
pub fn candidates(
    entries: &[HistoryEntry],
    current_turn_seq: i64,
    current_request_id: &str,
) -> Vec<CandidateTurn> {
    let mut order: Vec<i64> = Vec::new();
    let mut grouped: std::collections::HashMap<i64, Vec<&HistoryEntry>> = Default::default();
    for entry in entries {
        if entry.turn_seq <= 0 || is_summary_kind(&entry.kind) {
            continue;
        }
        if entry.turn_seq == current_turn_seq
            && entry.request_id.trim() == current_request_id.trim()
        {
            continue;
        }
        if !grouped.contains_key(&entry.turn_seq) {
            order.push(entry.turn_seq);
        }
        grouped.entry(entry.turn_seq).or_default().push(entry);
    }
    order
        .iter()
        .filter_map(|seq| turn_candidate(&grouped[seq]))
        .collect()
}

// --------------------------------------------------- the current turn kept

fn omitted_tool_result_text(tool_name: &str) -> String {
    let name = match tool_name.trim() {
        "" => "tool",
        name => name,
    };
    format!(
        "[{name} result omitted by auto compaction because the preserved current turn still exceeded the context budget; rerun the relevant tool if exact output is needed]"
    )
}

/// The entry with its tool result cut down to `limit_bytes`, or nothing if
/// it stays as it is. `minimal` leaves only a note that the result is gone.
pub fn rewrite_tool_result_entry(
    entry: &HistoryEntry,
    limit_bytes: usize,
    minimal: bool,
) -> Option<HistoryEntry> {
    if entry.kind.trim() != "tool_result" {
        return None;
    }
    let mut payload = read_tool_result(entry)?;
    let tool_name = match payload.text("tool_name").trim() {
        "" => "tool".to_owned(),
        name => name.to_owned(),
    };
    let mut result_text = payload.text("result_text").trim().to_owned();
    if let Some(compacted) = compact_edit(&tool_name, &result_text) {
        result_text = compacted;
    }
    if minimal {
        result_text = omitted_tool_result_text(&tool_name);
        payload.tool_call = None;
    } else {
        if result_text.is_empty() {
            result_text = omitted_tool_result_text(&tool_name);
        } else {
            result_text = truncate_replay_text(&tool_name, &result_text, limit_bytes);
        }
        let call_len = payload.tool_call.as_ref().map_or(0, String::len);
        if call_len > limit_bytes || payload.text("result_text").len() > limit_bytes {
            payload.tool_call = None;
        }
    }
    payload.set("result_text", result_text);
    let encoded = write_tool_result(&payload);
    if raw_text(entry).trim() == encoded.trim() {
        return None;
    }
    let mut rewritten = entry.clone();
    rewritten.payload = RawValue::from_string(encoded).ok();
    Some(rewritten)
}

pub(crate) fn entry_tool_call_id(entry: &HistoryEntry) -> String {
    let id = entry.tool_call_id.trim();
    if !id.is_empty() {
        return id.to_owned();
    }
    let kind = entry.kind.trim();
    if kind != "tool_call" && kind != "tool_result" {
        return String::new();
    }
    let name = if kind == "tool_call" {
        "toolCallEntryPayload"
    } else {
        "toolResultEntryPayload"
    };
    read_texts(entry, name, &["tool_call_id"])
        .map(|texts| field(&texts, "tool_call_id").trim().to_owned())
        .unwrap_or_default()
}

fn needs_reasoning_carrier(entry: &HistoryEntry) -> bool {
    if entry.kind.trim() != "tool_call" {
        return false;
    }
    let Some(texts) = read_texts(
        entry,
        "toolCallEntryPayload",
        &["reasoning_content", "reasoning_signature"],
    ) else {
        return false;
    };
    field(&texts, "reasoning_content").trim().is_empty()
        || field(&texts, "reasoning_signature").trim().is_empty()
}

fn reasoning_carrier_index(
    entries: &[HistoryEntry],
    before: usize,
    turn_seq: i64,
    request_id: &str,
) -> Option<usize> {
    if entries.is_empty() || before == 0 {
        return None;
    }
    for index in (0..before).rev() {
        let entry = &entries[index];
        if entry.turn_seq != turn_seq || entry.request_id.trim() != request_id.trim() {
            continue;
        }
        match entry.kind.trim() {
            "assistant_text" => {
                let Some(texts) = read_texts(
                    entry,
                    "assistantTextPayload",
                    &["reasoning_content", "reasoning_signature"],
                ) else {
                    continue;
                };
                if !field(&texts, "reasoning_content").trim().is_empty()
                    && !field(&texts, "reasoning_signature").trim().is_empty()
                {
                    return Some(index);
                }
            }
            "user_message" | "request_context" => return None,
            _ => {}
        }
    }
    None
}

fn should_preserve(entry: &HistoryEntry, latest_tool_call_id: &str) -> bool {
    match entry.kind.trim() {
        "request_context" | "user_message" => true,
        "tool_call" | "tool_result" => {
            let id = entry_tool_call_id(entry);
            !id.is_empty() && id == latest_tool_call_id.trim()
        }
        "metadata" => {
            let Some(raw) = entry.payload.as_ref() else {
                return false;
            };
            let Some(texts) =
                decode_struct(raw.get(), "", "metadataPayload", &[("type", Kind::Text)]).into_ok()
            else {
                return false;
            };
            matches!(field(&texts, "type").trim(), "mode" | "run_request")
        }
        _ => false,
    }
}

trait IntoOk {
    fn into_ok(self) -> Option<std::collections::HashMap<&'static str, String>>;
}

impl IntoOk for crate::go_decode::Decoded {
    fn into_ok(self) -> Option<std::collections::HashMap<&'static str, String>> {
        self.error.is_none().then_some(self.texts)
    }
}

/// The id of the last tool call of the turn that has a result.
pub fn latest_completed_tool_call_id(
    entries: &[HistoryEntry],
    turn_seq: i64,
    request_id: &str,
) -> String {
    let mut latest = String::new();
    for entry in entries {
        if entry.turn_seq != turn_seq
            || entry.request_id.trim() != request_id.trim()
            || entry.kind.trim() != "tool_result"
        {
            continue;
        }
        let mut id = entry.tool_call_id.trim().to_owned();
        if id.is_empty() {
            id = read_texts(entry, "toolResultEntryPayload", &["tool_call_id"])
                .map(|texts| field(&texts, "tool_call_id").trim().to_owned())
                .unwrap_or_default();
        }
        if !id.is_empty() {
            latest = id;
        }
    }
    latest
}

/// Which entries of the current turn survive compaction.
pub fn preserved_indexes(
    entries: &[HistoryEntry],
    turn_seq: i64,
    request_id: &str,
    latest_tool_call_id: &str,
) -> HashSet<usize> {
    let mut preserved = HashSet::new();
    if entries.is_empty() || turn_seq <= 0 {
        return preserved;
    }
    let request_id = request_id.trim();
    let tool_call_id = latest_tool_call_id.trim();
    let mut latest_call: Option<usize> = None;
    for (index, entry) in entries.iter().enumerate() {
        if entry.turn_seq != turn_seq || entry.request_id.trim() != request_id {
            continue;
        }
        if should_preserve(entry, tool_call_id) {
            preserved.insert(index);
        }
        if entry.kind.trim() == "tool_call" && entry_tool_call_id(entry) == tool_call_id {
            latest_call = Some(index);
        }
    }
    let Some(call) = latest_call else {
        return preserved;
    };
    if !needs_reasoning_carrier(&entries[call]) {
        return preserved;
    }
    if let Some(carrier) = reasoning_carrier_index(entries, call, turn_seq, request_id) {
        preserved.insert(carrier);
    }
    preserved
}

/// The entries of the current turn that go on after the summary.
pub fn preserved_current_turn_entries(entries: &[HistoryEntry], plan: &Plan) -> Vec<HistoryEntry> {
    if entries.is_empty() || !plan.preserve_current_turn_inputs {
        return Vec::new();
    }
    let latest =
        latest_completed_tool_call_id(entries, plan.current_turn_seq, &plan.current_request_id);
    let indexes = preserved_indexes(
        entries,
        plan.current_turn_seq,
        &plan.current_request_id,
        &latest,
    );
    let mut preserved = Vec::with_capacity(indexes.len());
    for (index, entry) in entries.iter().enumerate() {
        if !indexes.contains(&index) {
            continue;
        }
        let mut entry = entry.clone();
        match entry.kind.trim() {
            "compaction_summary" | "compacted_summary" | "compaction_request" => continue,
            "tool_result" => {
                if let Some(rewritten) =
                    rewrite_tool_result_entry(&entry, PRESERVED_TOOL_RESULT_LIMIT_BYTES, false)
                {
                    entry = rewritten;
                }
            }
            _ => {}
        }
        preserved.push(entry);
    }
    preserved
}

// ------------------------------------------------------------ the entries

fn system_entry(plan: &Plan, kind: &str, payload: String) -> HistoryEntry {
    HistoryEntry {
        turn_seq: plan.current_turn_seq,
        request_id: plan.current_request_id.trim().to_owned(),
        role: "system".into(),
        kind: kind.into(),
        payload: RawValue::from_string(payload).ok(),
        ..HistoryEntry::default()
    }
}

/// The entry that holds the summary in place of the turns it covers.
pub fn summary_entry(plan: &Plan, summary_text: &str) -> HistoryEntry {
    let mut payload = format!("{{\"summary\":{}", go_json::encode_str(summary_text.trim()));
    let trigger = plan.trigger.trim();
    if !trigger.is_empty() {
        payload.push_str(&format!(",\"trigger\":{}", go_json::encode_str(trigger)));
    }
    if plan.current_turn_seq != 0 {
        payload.push_str(&format!(",\"current_turn_seq\":{}", plan.current_turn_seq));
    }
    let request_id = plan.current_request_id.trim();
    if !request_id.is_empty() {
        payload.push_str(&format!(
            ",\"current_request_id\":{}",
            go_json::encode_str(request_id)
        ));
    }
    if plan.compact_turn_count != 0 {
        payload.push_str(&format!(
            ",\"compact_turn_count\":{}",
            plan.compact_turn_count
        ));
    }
    if plan.messages_to_compact != 0 {
        payload.push_str(&format!(
            ",\"messages_to_compact\":{}",
            plan.messages_to_compact
        ));
    }
    if plan.preserve_current_turn_inputs {
        payload.push_str(",\"preserve_current_turn_inputs\":true");
    }
    payload.push('}');
    system_entry(plan, "compacted_summary", payload)
}

/// The entry that records a summary was asked for.
pub fn request_entry(plan: &Plan) -> HistoryEntry {
    let payload = go_json::encode(&json!({
        "trigger": plan.trigger.trim(),
        "context_tokens": plan.context_tokens,
        "context_window_size": plan.context_window_size,
        "reserve_tokens": plan.reserve_tokens,
        "messages_to_compact": plan.messages_to_compact,
        "compact_turn_count": plan.compact_turn_count,
        "request_source": plan.request_source.trim(),
        "summary_model_call_id": plan.summary_model_call_id.trim(),
    }));
    system_entry(plan, "compaction_request", payload)
}

/// The entry that records a compaction failed.
pub fn failed_entry(plan: Option<&Plan>, cause: Option<&str>) -> HistoryEntry {
    let mut payload = serde_json::Map::new();
    payload.insert("error".into(), json!("compaction failed"));
    if let Some(cause) = cause.map(str::trim).filter(|cause| !cause.is_empty()) {
        payload.insert("error".into(), json!(cause));
    }
    let mut entry = HistoryEntry {
        role: "system".into(),
        kind: "compaction_failed".into(),
        ..HistoryEntry::default()
    };
    if let Some(plan) = plan {
        payload.insert("trigger".into(), json!(plan.trigger.trim()));
        payload.insert("request_source".into(), json!(plan.request_source.trim()));
        payload.insert(
            "summary_model_call_id".into(),
            json!(plan.summary_model_call_id.trim()),
        );
        entry.turn_seq = plan.current_turn_seq;
        entry.request_id = plan.current_request_id.trim().to_owned();
    }
    entry.payload = RawValue::from_string(go_json::encode(&Value::Object(payload))).ok();
    entry
}

/// What replaces the history: the summary, the plan and to-dos that were
/// current (`runtime_state`, already built), and the current turn's inputs.
pub fn compacted_context_entries(
    conversation: Option<&ConversationFile>,
    plan: &Plan,
    summary_text: &str,
    runtime_state: Option<HistoryEntry>,
) -> Vec<HistoryEntry> {
    let mut entries = vec![summary_entry(plan, summary_text)];
    entries.extend(runtime_state);
    if let Some(conversation) = conversation
        && plan.preserve_current_turn_inputs
    {
        entries.extend(preserved_current_turn_entries(&conversation.entries, plan));
    }
    entries
}

/// Puts the compacted history in place of the old one and starts the usage
/// count over.
pub fn apply(
    conversation: &mut ConversationFile,
    plan: &Plan,
    summary_text: &str,
    runtime_state: Option<HistoryEntry>,
) {
    let replacement =
        compacted_context_entries(Some(conversation), plan, summary_text, runtime_state);
    conversation.entries = Vec::new();
    conversation.next_entry_seq = 1;
    conversation.next_turn_seq = 1;
    conversation.append(crate::checkpoint_persist::reset_entry_sequences(
        &replacement,
    ));
    conversation.token_details_used_tokens = 0;
    conversation.usage_anchor_tokens = 0;
    conversation.usage_anchor_message_count = 0;
    conversation.auto_compaction_pending = false;
    conversation.auto_compaction_prompt_tokens = 0;
    conversation.auto_compaction_reserve_tokens = 0;
    conversation.auto_compaction_triggered_at = String::new();
    conversation.auto_compaction_source_model_call_id = String::new();
    if conversation.token_details_max_tokens == 0 {
        conversation.token_details_max_tokens = MAX_TOKENS_WHEN_UNKNOWN;
    }
}

/// The summary used when no model writes one: what is known of the turns,
/// cut to size.
pub fn fallback_summary(plan: Option<&Plan>) -> String {
    let mut sections = vec![
        "Conversation summary".to_owned(),
        "Earlier context was compacted into this summary. Preserve the facts, decisions, tool results, and user intent below when continuing the conversation.".to_owned(),
    ];
    let Some(plan) = plan else {
        return sections.join("\n\n");
    };
    if !plan.existing_summary.trim().is_empty() {
        sections.push(format!(
            "Previous summary:\n{}",
            truncate_text(&plan.existing_summary, SUMMARY_MAX_CHARS / 4)
        ));
    }
    let mut lines = Vec::new();
    for (index, item) in plan.compacted_turns.iter().enumerate() {
        let mut parts = Vec::new();
        if !item.user_text.trim().is_empty() {
            parts.push(format!("user={}", truncate_text(&item.user_text, 400)));
        }
        for step in &item.steps {
            if step.trim().is_empty() {
                continue;
            }
            parts.push(truncate_text(step, 400));
        }
        if parts.is_empty() {
            continue;
        }
        lines.push(format!("{}. {}", index + 1, parts.join(" | ")));
    }
    if !lines.is_empty() {
        sections.push(format!(
            "Compacted turns:\n{}",
            truncate_text(&lines.join("\n"), SUMMARY_MAX_CHARS / 2)
        ));
    }
    if !plan.hook_message.trim().is_empty() {
        sections.push(format!(
            "Compaction note:\n{}",
            truncate_text(&plan.hook_message, 800)
        ));
    }
    if !plan.manual_instruction.trim().is_empty() {
        sections.push(format!(
            "Manual summarize instruction:\n{}",
            truncate_text(&plan.manual_instruction, 800)
        ));
    }
    truncate_text(&sections.join("\n\n"), SUMMARY_MAX_CHARS)
        .trim()
        .to_owned()
}

/// Go returns a `compactionTerminalError` here: the overflow code is what
/// the service reads to classify the failure as terminal, the message is
/// what the failed entry carries.
pub fn validate_candidate_budget(
    estimated_tokens: i64,
    plan: &Plan,
) -> Result<(), crate::compaction_summary::TerminalError> {
    let budget = plan.context_window_size - plan.reserve_tokens;
    if budget > 0 && estimated_tokens <= budget {
        return Ok(());
    }
    let message = if plan.preserve_current_turn_inputs {
        format!(
            "compaction result still exceeds context budget after preserving the current user input (estimated={estimated_tokens} budget={budget})"
        )
    } else {
        format!(
            "compaction result still exceeds context budget after rebuilding the summary (estimated={estimated_tokens} budget={budget})"
        )
    };
    Err(crate::compaction_summary::TerminalError {
        code: crate::compaction::OVERFLOW_TERMINAL_CODE.into(),
        message,
    })
}

/// The text of every compaction summary in the history, oldest first.
pub fn summary_texts(conversation: &ConversationFile) -> Vec<String> {
    let mut texts = Vec::new();
    for entry in &conversation.entries {
        if !is_summary_kind(&entry.kind) {
            continue;
        }
        let Some(fields) = read_texts(entry, "compactionSummaryEntryPayload", &["summary"]) else {
            continue;
        };
        let text = field(&fields, "summary");
        if !text.trim().is_empty() {
            texts.push(text.trim().to_owned());
        }
    }
    texts
}

/// The text of the last compaction summary in the history.
pub fn existing_summary_text(conversation: &ConversationFile) -> String {
    summary_texts(conversation).pop().unwrap_or_default()
}

/// What a plan that summarizes every past turn is made from.
pub struct LegacyRequest<'a> {
    pub conversation: &'a ConversationFile,
    /// What the context is taken to hold; nothing is planned for 0.
    pub context_tokens: i64,
    pub message_count: usize,
    pub turn_seq: i64,
    pub request_id: &'a str,
    pub latest_user_text: &'a str,
    pub trigger: &'a str,
    pub preserve_current_turn_inputs: bool,
    pub manual_instruction: &'a str,
}

/// The plan for summarizing all turns but the current one, as `/summarize`
/// and the last-resort compaction before a request do; none if there is
/// nothing to summarize.
pub fn legacy_plan(request: &LegacyRequest) -> Option<Plan> {
    let conversation = request.conversation;
    let window = crate::compaction::window_size(conversation.token_details_max_tokens);
    if request.context_tokens <= 0 {
        return None;
    }
    let request_id = request.request_id.trim();
    let entries = crate::history::without_canceled_turns(&conversation.entries);
    let found = candidates(&entries, request.turn_seq, request_id);
    if found.is_empty() {
        return None;
    }
    let to_compact: i64 = found.iter().map(|c| i64::from(c.replay_count)).sum();
    Some(Plan {
        trigger: request.trigger.to_owned(),
        context_tokens: request.context_tokens,
        context_window_size: window,
        context_usage_percent: request.context_tokens as f64 / window as f64,
        reserve_tokens: crate::recovery::COMPACTION_AUTO_RESERVE_TOKENS,
        message_count: clamp_i32(request.message_count as i64),
        messages_to_compact: clamp_i32(to_compact),
        compact_turn_count: clamp_i32(found.len() as i64),
        is_first_compaction: summary_texts(conversation).is_empty(),
        existing_summary: existing_summary_text(conversation),
        compacted_turns: found.into_iter().map(|c| c.summary).collect(),
        manual_instruction: request.manual_instruction.trim().to_owned(),
        request_source: REQUEST_SOURCE_PROMPT_ASSET.to_owned(),
        current_turn_seq: request.turn_seq,
        current_request_id: request_id.to_owned(),
        current_user_text: request.latest_user_text.trim().to_owned(),
        preserve_current_turn_inputs: request.preserve_current_turn_inputs,
        ..Plan::default()
    })
}

fn clamp_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The summary as the checkpoint stores it; nothing for an empty one.
pub fn conversation_summary_bytes(summary: &str) -> Vec<u8> {
    let text = summary.trim();
    if text.is_empty() {
        return Vec::new();
    }
    agent::ConversationSummary {
        summary: text.to_owned(),
    }
    .encode_to_vec()
}
