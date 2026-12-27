//! Keeping a delegated worker's messages inside its context budget: how big
//! the budget is, which tool outputs to cut short, and which whole turns to
//! drop. A tool batch (an assistant message and the results that answer it)
//! is kept or dropped as one piece, so the provider never sees a result
//! without its call.

use std::collections::HashSet;

use crate::go_fmt::quoted;
use crate::model::types::Message;
use crate::recovery::{COMPACTION_AUTO_RESERVE_TOKENS, OUTPUT_SAFETY_TOKENS};
use crate::terminal_file::lossy_per_byte;

const SNIP_THRESHOLD_BYTES: usize = 16 * 1024;
const SNIP_TARGET_BYTES: usize = 4 * 1024;
const BUDGET_FLOOR: i64 = 16_000;
const WINDOW_RATIO: f64 = 0.8;
const KEEP_TURNS: usize = 4;

const TOKENS_PER_MESSAGE: i64 = 8;
const TOKENS_PER_TOOL_CALL: i64 = 6;
const TOKENS_PER_IMAGE: i64 = 1024;

/// How much a worker may send for a model with this context window; 0 when
/// the window is unknown, which turns proactive compaction off.
pub fn budget_for_window(window: i64) -> i64 {
    if window <= 0 {
        return 0;
    }
    let budget = (WINDOW_RATIO * window as f64) as i64 - COMPACTION_AUTO_RESERVE_TOKENS;
    if budget >= BUDGET_FLOOR {
        return budget;
    }
    // The floor guards quality on large windows; it never licenses an input
    // that leaves no room for the provider's output reserve.
    let most = window - OUTPUT_SAFETY_TOKENS;
    if most < 1 {
        1
    } else if most < BUDGET_FLOOR {
        most
    } else {
        BUDGET_FLOOR
    }
}

/// Whether a provider error says the context was too large, so compacting
/// and retrying may help.
pub fn is_context_overflow(error: &str) -> bool {
    let text = crate::shell_circuit::lower(error);
    [
        "context_too_large",
        "context_length_exceeded",
        "exceeds the context window",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

pub fn omitted_text(tool_name: &str) -> String {
    let name = match tool_name.trim() {
        "" => "tool",
        name => name,
    };
    format!("[工具输出过长已省略（工具: {name}）]")
}

/// A rough token count: a third of the characters, plus a token per newline.
pub fn estimate_text(text: &str) -> i64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let runes = trimmed.chars().count() as i64;
    let newlines = trimmed.matches('\n').count() as i64;
    ((runes + 2) / 3 + newlines).max(1)
}

fn estimate_parts(message: &Message) -> i64 {
    let count_text = message.content.trim().is_empty();
    let mut total = 0;
    for part in &message.content_parts {
        match part.kind().as_str() {
            "text" => {
                if count_text {
                    total += estimate_text(&part.text);
                }
            }
            "image" => {
                total += TOKENS_PER_IMAGE;
                if let Some(image) = &part.image {
                    total += estimate_text(&image.mime_type) + estimate_text(&image.path);
                }
            }
            _ => {}
        }
    }
    total
}

pub fn estimate_message(message: &Message) -> i64 {
    let mut total = TOKENS_PER_MESSAGE
        + estimate_text(&message.role)
        + estimate_text(&message.content)
        + estimate_parts(message)
        + estimate_text(&message.reasoning_content)
        + estimate_text(&message.reasoning_signature)
        + estimate_text(&message.tool_call_id)
        + estimate_text(&message.name);
    for call in &message.tool_calls {
        total += TOKENS_PER_TOOL_CALL
            + estimate_text(&call.id)
            + estimate_text(&call.call_type)
            + estimate_text(&call.function.name)
            + estimate_text(&call.function.arguments);
    }
    total
}

pub fn estimate_messages(messages: &[Message]) -> i64 {
    messages.iter().map(estimate_message).sum()
}

/// What a compaction pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub snipped: usize,
    pub dropped: usize,
    pub before_tokens: i64,
    pub after_tokens: i64,
    pub before_groups: usize,
    pub after_groups: usize,
}

fn role(message: &Message) -> &str {
    message.role.trim()
}

/// A run of messages that stands or falls together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub start: usize,
    pub end: usize,
    pub protected: bool,
    pub has_tools: bool,
}

fn snip(message: &mut Message) {
    let head = &message.content.as_bytes()[..SNIP_TARGET_BYTES];
    message.content = lossy_per_byte(head) + &omitted_text(&message.name);
}

/// Cut long tool results down until the messages fit. The newest tool
/// message is left whole.
pub fn snip_oversized_tool_results(
    messages: &mut [Message],
    budget: i64,
    mut stats: Option<&mut Stats>,
) -> bool {
    if budget <= 0 || messages.is_empty() {
        return false;
    }
    let mut changed = false;
    if let Some(stats) = stats.as_deref_mut() {
        stats.before_tokens = estimate_messages(messages);
    }
    let newest = messages.iter().rposition(|m| role(m) == "tool");
    while estimate_messages(messages) > budget {
        let target = messages.iter().enumerate().position(|(index, message)| {
            Some(index) != newest
                && role(message) == "tool"
                && message.content.len() > SNIP_THRESHOLD_BYTES
        });
        let Some(target) = target else { break };
        snip(&mut messages[target]);
        changed = true;
        if let Some(stats) = stats.as_deref_mut() {
            stats.snipped += 1;
        }
    }
    if let Some(stats) = stats {
        stats.after_tokens = estimate_messages(messages);
    }
    changed
}

/// Split messages into groups, or say why they cannot be (an orphan result,
/// a call without an id, a batch left half answered).
pub fn group(messages: &[Message]) -> Result<Vec<Group>, String> {
    let mut groups: Vec<Group> = Vec::with_capacity(messages.len());
    let mut call_ids: HashSet<String> = HashSet::new();
    let first_user = messages.iter().position(|m| role(m) == "user");
    let last_user = messages.iter().rposition(|m| role(m) == "user");
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        match role(message) {
            "tool" => {
                return Err(format!(
                    "orphan delegated tool result {}",
                    quoted(message.tool_call_id.trim())
                ));
            }
            "user" => {
                let mut end = index;
                // A user turn takes its plain assistant reply with it; the
                // first and the latest user turns are protected.
                if let Some(next) = messages.get(index + 1)
                    && role(next) == "assistant"
                    && next.tool_calls.is_empty()
                {
                    end = index + 1;
                }
                groups.push(Group {
                    start: index,
                    end,
                    protected: Some(index) == first_user || Some(index) == last_user,
                    has_tools: false,
                });
                index = end + 1;
            }
            "assistant" => {
                if message.tool_calls.is_empty() {
                    groups.push(Group {
                        start: index,
                        end: index,
                        protected: false,
                        has_tools: false,
                    });
                    index += 1;
                    continue;
                }
                let mut expected: HashSet<String> = HashSet::new();
                for call in &message.tool_calls {
                    let id = call.id.trim().to_string();
                    if id.is_empty() {
                        return Err("delegated assistant tool call is missing an id".to_string());
                    }
                    if !call_ids.insert(id.clone()) {
                        return Err(format!("duplicate delegated tool call id {}", quoted(&id)));
                    }
                    expected.insert(id);
                }
                let mut end = index;
                if let Some(next) = messages.get(index + 1)
                    && role(next) != "tool"
                {
                    return Err(incomplete(index));
                }
                let mut seen: HashSet<String> = HashSet::new();
                while let Some(next) = messages.get(end + 1)
                    && role(next) == "tool"
                {
                    end += 1;
                    let id = next.tool_call_id.trim().to_string();
                    if !expected.contains(&id) {
                        return Err(format!(
                            "delegated tool result {} does not match its assistant batch",
                            quoted(&id)
                        ));
                    }
                    if !seen.insert(id.clone()) {
                        return Err(format!("duplicate delegated tool result {}", quoted(&id)));
                    }
                }
                if seen.len() != expected.len() {
                    return Err(incomplete(index));
                }
                groups.push(Group {
                    start: index,
                    end,
                    protected: false,
                    has_tools: true,
                });
                index = end + 1;
            }
            other => {
                groups.push(Group {
                    start: index,
                    end: index,
                    protected: other == "system"
                        || Some(index) == first_user
                        || Some(index) == last_user,
                    has_tools: false,
                });
                index += 1;
            }
        }
    }
    if let Some(last) = groups.last_mut() {
        last.protected = true;
    }
    Ok(groups)
}

fn incomplete(index: usize) -> String {
    format!("incomplete delegated tool batch after assistant message {index}")
}

fn kept_tokens(messages: &[Message], groups: &[Group], keep: &[bool]) -> i64 {
    groups
        .iter()
        .zip(keep)
        .filter(|(_, keep)| **keep)
        .map(|(group, _)| estimate_messages(&messages[group.start..=group.end]))
        .sum()
}

/// A copy of the messages that fits the budget: old tool outputs cut short,
/// then whole old groups dropped. The input is left alone. An error means the
/// tool batches were not well formed, and nothing is changed.
pub fn window(
    messages: &[Message],
    budget: i64,
    mut stats: Option<&mut Stats>,
) -> Result<(Vec<Message>, bool), String> {
    let mut working: Vec<Message> = messages.to_vec();
    if budget <= 0 || working.is_empty() {
        return Ok((working, false));
    }
    let groups = group(&working)?;
    if let Some(stats) = stats.as_deref_mut() {
        stats.before_tokens = estimate_messages(&working);
        stats.before_groups = groups.len();
    }
    let mut changed = false;
    // Older tool batches may be cut short; the newest stays whole.
    while estimate_messages(&working) > budget {
        let target = groups
            .iter()
            .filter(|group| !group.protected && group.has_tools)
            .find_map(|group| {
                (group.start..=group.end).find(|&index| {
                    role(&working[index]) == "tool"
                        && working[index].content.len() > SNIP_THRESHOLD_BYTES
                })
            });
        let Some(target) = target else { break };
        snip(&mut working[target]);
        changed = true;
        if let Some(stats) = stats.as_deref_mut() {
            stats.snipped += 1;
        }
    }
    let mut keep = vec![true; groups.len()];
    while kept_tokens(&working, &groups, &keep) > budget {
        let Some(index) = (0..groups.len()).find(|&i| keep[i] && !groups[i].protected) else {
            break;
        };
        keep[index] = false;
        changed = true;
        if let Some(stats) = stats.as_deref_mut() {
            stats.dropped += 1;
        }
    }
    let mut out = Vec::with_capacity(working.len());
    for (index, group) in groups.iter().enumerate() {
        if keep[index] {
            out.extend_from_slice(&working[group.start..=group.end]);
        }
    }
    group(&out)?;
    if let Some(stats) = stats {
        stats.after_tokens = estimate_messages(&out);
        stats.after_groups = groups.len() - stats.dropped;
    }
    Ok((out, changed))
}

/// The proactive pass: window the messages, or leave them as they are when
/// they cannot be windowed safely.
pub fn maybe_compact(
    messages: Vec<Message>,
    budget: i64,
    stats: Option<&mut Stats>,
) -> (Vec<Message>, bool) {
    if budget <= 0 || messages.is_empty() {
        return (messages, false);
    }
    match window(&messages, budget, stats) {
        Ok(result) => result,
        Err(_) => (messages, false),
    }
}

/// Drop the oldest assistant turns (an assistant message with the tool
/// results that follow it) until the messages fit. The system message, the
/// first user message and the last few turns stay.
pub fn drop_early(
    mut messages: Vec<Message>,
    budget: i64,
    mut stats: Option<&mut Stats>,
) -> (Vec<Message>, bool) {
    if budget <= 0 || messages.len() <= 2 {
        return (messages, false);
    }
    let mut changed = false;
    if let Some(stats) = stats.as_deref_mut()
        && stats.before_tokens == 0
    {
        stats.before_tokens = estimate_messages(&messages);
    }
    let mut keep_start = 0;
    let mut seen = 0;
    for index in (0..messages.len()).rev() {
        if role(&messages[index]) == "assistant" {
            seen += 1;
            if seen == KEEP_TURNS {
                keep_start = index;
                break;
            }
        }
    }
    while estimate_messages(&messages) > budget {
        let mut dropped = false;
        for index in 2..keep_start {
            if role(&messages[index]) != "assistant" {
                continue;
            }
            let mut end = index + 1;
            while end < messages.len() && role(&messages[end]) == "tool" {
                end += 1;
            }
            end -= 1;
            if end == index {
                continue;
            }
            messages.drain(index..=end);
            dropped = true;
            changed = true;
            if let Some(stats) = stats.as_deref_mut() {
                stats.dropped += 1;
            }
            let removed = end - index + 1;
            keep_start = keep_start.saturating_sub(removed);
            break;
        }
        if !dropped {
            break;
        }
    }
    if let Some(stats) = stats {
        stats.after_tokens = estimate_messages(&messages);
    }
    (messages, changed)
}

/// Whether the history may be cut just before this message: never at a tool
/// result carried in a user message, which would orphan its call.
pub fn is_safe_cut_boundary(messages: &[Message], index: usize) -> bool {
    let Some(message) = messages.get(index) else {
        return false;
    };
    match role(message) {
        "assistant" | "system" => true,
        "user" => message.tool_call_id.trim().is_empty(),
        _ => false,
    }
}

/// Where to cut so the most recent `preserve_tokens` of messages stay; `None`
/// when nothing past the system and first user message may be summarised.
pub fn cut_index(messages: &[Message], preserve_tokens: i64) -> Option<usize> {
    if messages.len() <= 2 {
        return None;
    }
    let mut total = 0;
    let mut candidate = messages.len() - 1;
    for index in (1..messages.len()).rev() {
        total += estimate_message(&messages[index]);
        if total >= preserve_tokens {
            candidate = index;
            break;
        }
    }
    while candidate > 1 && !is_safe_cut_boundary(messages, candidate) {
        candidate -= 1;
    }
    (candidate > 1).then_some(candidate)
}

const MAX_DEPTH: usize = 3;
const PRESERVE_RATIO: f64 = 0.5;
const SUMMARY_MAX_TOKENS: u32 = 2048;
const FALLBACK_SUMMARY_MAX_BYTES: usize = 2000;
const FALLBACK_SNIPPET_MAX_BYTES: usize = 400;
const AGGRESSIVE_SNIP_THRESHOLD_BYTES: usize = 8 * 1024;

/// The instruction the summarising model is given.
pub fn summary_prompt() -> &'static str {
    "你是一个对话摘要器。请将以下子代理工作历史压缩为简洁的摘要。\n要求：\n1. 以第一人称（\"我\"）书写，仿佛你在向自己回顾之前的工作\n2. 保留关键信息：文件名、函数名、工具调用结果、发现的问题、已做的决策\n3. 对较早的工作少写细节，对最近的工作多写细节\n4. 不要包含代码块\n5. 摘要长度不超过 2000 字"
}

/// Bytes `[..limit]` of the text. Go slices strings by byte, so a cut can
/// land inside a character.
fn bytes_prefix(text: &str, limit: usize) -> Vec<u8> {
    text.as_bytes()[..limit.min(text.len())].to_vec()
}

fn upper(role: &str) -> String {
    // Go upper-cases per character and keeps one that has no single-character form.
    role.chars()
        .map(|c| {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

fn tool_label(message: &Message) -> &str {
    match message.name.trim() {
        "" => "tool",
        name => name,
    }
}

/// The messages as plain text for the summariser: `# USER`, `# ASSISTANT`,
/// `# TOOL (name)` headings over the (shortened) text.
pub fn serialize_for_summary(messages: &[Message]) -> String {
    let mut out: Vec<u8> = Vec::new();
    for message in messages {
        let role = message.role.trim();
        match role {
            "user" if !message.tool_call_id.trim().is_empty() => {
                out.extend_from_slice(format!("# TOOL ({})\n", tool_label(message)).as_bytes());
            }
            "user" => out.extend_from_slice(b"# USER\n"),
            "assistant" => out.extend_from_slice(b"# ASSISTANT\n"),
            "system" => out.extend_from_slice(b"# SYSTEM\n"),
            other => out.extend_from_slice(format!("# {}\n", upper(other)).as_bytes()),
        }
        let text = message.content.trim();
        if text.len() > FALLBACK_SNIPPET_MAX_BYTES * 2 {
            out.extend(bytes_prefix(text, FALLBACK_SNIPPET_MAX_BYTES * 2));
            out.extend_from_slice(b"...");
        } else {
            out.extend_from_slice(text.as_bytes());
        }
        out.extend_from_slice(b"\n\n");
    }
    lossy_per_byte(&out)
}

/// What is asked of the summarising model.
#[derive(Clone, Debug)]
pub struct SummaryRequest {
    pub messages: Vec<Message>,
    pub model_call_id: String,
    pub max_tokens: u32,
}

/// What the summarising model sends back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryEvent {
    Text(String),
    /// The model tried to call a tool.
    ToolLikeCompleted,
    ProviderError(Option<String>),
}

/// A model that can write a summary. It streams events into `sink`, which
/// may refuse one by returning an error that ends the stream.
pub trait SummaryProvider {
    fn stream(
        &mut self,
        request: &SummaryRequest,
        sink: &mut dyn FnMut(SummaryEvent) -> Result<(), String>,
    ) -> Result<(), String>;
}

/// Ask the model for a summary of `messages`.
pub fn generate_summary(
    provider: &mut dyn SummaryProvider,
    messages: &[Message],
    model_call_id: &str,
) -> Result<String, String> {
    if messages.is_empty() {
        return Err("delegated compaction summary unavailable".to_string());
    }
    let request = SummaryRequest {
        messages: vec![
            Message {
                role: "system".to_string(),
                content: summary_prompt().to_string(),
                ..Message::default()
            },
            Message {
                role: "user".to_string(),
                content: format!("对话历史：\n\n{}", serialize_for_summary(messages)),
                ..Message::default()
            },
        ],
        model_call_id: model_call_id.to_string(),
        max_tokens: SUMMARY_MAX_TOKENS,
    };
    let mut accumulated = String::new();
    provider.stream(&request, &mut |event| match event {
        SummaryEvent::Text(text) => {
            accumulated.push_str(&text);
            Ok(())
        }
        SummaryEvent::ToolLikeCompleted => {
            Err("compaction summary must not invoke tools".to_string())
        }
        SummaryEvent::ProviderError(Some(error)) => Err(error),
        SummaryEvent::ProviderError(None) => {
            Err("delegated compaction summary provider error".to_string())
        }
    })?;
    let summary = accumulated.trim();
    if summary.is_empty() {
        return Err("delegated compaction summary produced empty output".to_string());
    }
    Ok(summary.to_string())
}

/// A summary made without a model, for when the model failed: one bracketed
/// line per user or assistant message, each shortened.
pub fn fallback_summary(messages: &[Message]) -> String {
    let mut out: Vec<u8> = "以下是之前工作的摘要（LLM 摘要失败，使用确定性回退）：\n\n"
        .as_bytes()
        .to_vec();
    for message in messages {
        let text = message.content.trim();
        if text.is_empty() {
            continue;
        }
        let mut snippet = if text.len() > FALLBACK_SNIPPET_MAX_BYTES {
            let mut cut = bytes_prefix(text, FALLBACK_SNIPPET_MAX_BYTES);
            cut.extend_from_slice(b"...");
            cut
        } else {
            text.as_bytes().to_vec()
        };
        match message.role.trim() {
            "user" => {
                let head = if message.tool_call_id.trim().is_empty() {
                    "[用户: ".to_string()
                } else {
                    format!("[工具结果({}): ", tool_label(message))
                };
                out.extend_from_slice(head.as_bytes());
            }
            "assistant" => out.extend_from_slice("[助手: ".as_bytes()),
            _ => continue,
        }
        out.append(&mut snippet);
        out.extend_from_slice(b"]\n");
    }
    if out.len() > FALLBACK_SUMMARY_MAX_BYTES {
        out.truncate(FALLBACK_SUMMARY_MAX_BYTES);
        out.extend_from_slice("\n...(截断)".as_bytes());
    }
    lossy_per_byte(&out)
}

/// How much input a summary request may carry: what the model's window
/// allows, but never more than the budget of the pass it serves.
pub fn summary_input_budget(context_window: Option<u32>, pass_budget: i64) -> i64 {
    let mut budget = context_window.map_or(0, |window| budget_for_window(i64::from(window)));
    if budget <= 0 || (pass_budget > 0 && pass_budget < budget) {
        budget = pass_budget;
    }
    budget
}

/// Like `snip_oversized_tool_results`, with a lower threshold (8K) and no
/// statistics.
pub fn snip_aggressively(messages: &mut [Message], budget: i64) -> bool {
    if budget <= 0 || messages.is_empty() {
        return false;
    }
    let mut changed = false;
    let newest = messages.iter().rposition(|m| role(m) == "tool");
    while estimate_messages(messages) > budget {
        let target = messages.iter().enumerate().position(|(index, message)| {
            Some(index) != newest
                && role(message) == "tool"
                && message.content.len() > AGGRESSIVE_SNIP_THRESHOLD_BYTES
        });
        let Some(target) = target else { break };
        snip(&mut messages[target]);
        changed = true;
    }
    changed
}

/// Shrink the messages by summarising the older part with a model (falling
/// back to a plain digest when it fails), keeping the system message and the
/// recent tail, and doing it again on what is left until it fits or the
/// depth runs out. Returns the messages and whether they changed.
pub fn compact_with_summary(
    provider: &mut dyn SummaryProvider,
    task_id: &str,
    context_window: Option<u32>,
    messages: Vec<Message>,
    budget: i64,
    depth: usize,
) -> (Vec<Message>, bool) {
    if budget <= 0 || messages.len() <= 2 {
        return (messages, false);
    }
    let mut working = messages;
    let snip_changed = snip_aggressively(&mut working, budget);
    if estimate_messages(&working) <= budget {
        return (working, snip_changed);
    }
    let preserve = (budget as f64 * PRESERVE_RATIO) as i64;
    let Some(cut) = cut_index(&working, preserve) else {
        return (working, snip_changed);
    };
    let mut to_summarize: Vec<Message> = working[..cut].to_vec();
    let tail: Vec<Message> = working[cut..].to_vec();
    let summary_budget = summary_input_budget(context_window, budget);
    if summary_budget > 0 && estimate_messages(&to_summarize) > summary_budget {
        snip_aggressively(&mut to_summarize, summary_budget);
        if estimate_messages(&to_summarize) > summary_budget
            && let Some(inner) = cut_index(
                &to_summarize,
                (summary_budget as f64 * PRESERVE_RATIO) as i64,
            )
        {
            to_summarize.truncate(inner);
        }
    }
    let model_call_id = format!("{}-compaction-{}", task_id.trim(), depth + 1);
    let mut result = generate_summary(provider, &to_summarize, &model_call_id);
    if result.is_err() && to_summarize.len() > 4 {
        // Halve the input and try once more before giving up on the model.
        let half = &to_summarize[..to_summarize.len() / 2];
        if let Ok(retried) = generate_summary(provider, half, &format!("{model_call_id}-retry")) {
            result = Ok(retried);
        }
    }
    let summary = result.unwrap_or_else(|_| fallback_summary(&to_summarize));
    let mut rebuilt: Vec<Message> = Vec::new();
    if role(&working[0]) == "system" {
        rebuilt.push(working[0].clone());
    }
    rebuilt.push(Message {
        role: "user".to_string(),
        content: format!("[之前工作摘要]\n{summary}\n\n（以上是之前工作的摘要，以下是最近的对话）"),
        ..Message::default()
    });
    rebuilt.extend(tail);
    if group(&rebuilt).is_err() {
        return (working, snip_changed);
    }
    if estimate_messages(&rebuilt) > budget && depth < MAX_DEPTH {
        return compact_with_summary(
            provider,
            task_id,
            context_window,
            rebuilt,
            budget,
            depth + 1,
        );
    }
    (rebuilt, true)
}
