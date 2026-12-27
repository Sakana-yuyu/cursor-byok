//! Tidies the conversation before it is sent to a provider.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cursor_core::modelcontext;

use super::types::{ContentPart, ImageContent, Message, ToolCall};

const UNAVAILABLE_IMAGE: &str = "[图片文件不可访问，已省略]";
const TEMP_DIRECTORY: &str = "cursor-byok-images";
const DOWNLOAD_LIMIT: usize = 50 << 20;

/// Drops turns that only mattered for replay and assistant prefill, which
/// providers that need a user or tool message last would reject.
pub fn sanitize(messages: &[Message]) -> Vec<Message> {
    let mut merged: Vec<Message> = Vec::with_capacity(messages.len());
    for message in messages.iter().filter(|m| !is_placeholder(m)) {
        match merged.last_mut() {
            Some(last) if can_merge(last, message) => merge(last, message),
            _ => merged.push(message.clone()),
        }
    }
    let mut kept = trim_unanswered_calls(&merged);
    while kept.last().is_some_and(is_prefill) {
        kept.pop();
    }
    kept
}

fn is_bare(message: &Message) -> bool {
    message.tool_call_id.trim().is_empty() && message.name.trim().is_empty()
}

/// An assistant turn with no answer, call or signature. Reasoning alone does
/// not count: some gateways reject it.
fn is_placeholder(message: &Message) -> bool {
    message.role.trim() == "assistant"
        && message.tool_calls.is_empty()
        && message.content_parts.is_empty()
        && is_bare(message)
        && message.reasoning_signature.trim().is_empty()
        && message.content.trim().is_empty()
}

fn is_prefill(message: &Message) -> bool {
    message.role.trim() == "assistant"
        && message.tool_calls.is_empty()
        && is_bare(message)
        && !(message.content.trim().is_empty() && message.reasoning_content.trim().is_empty())
}

/// Calls that follow an assistant turn without text belong to it.
fn can_merge(last: &Message, current: &Message) -> bool {
    last.role.trim() == "assistant"
        && current.role.trim() == "assistant"
        && !current.tool_calls.is_empty()
        && is_bare(last)
        && is_bare(current)
        && current.content.trim().is_empty()
        && current.content_parts.is_empty()
}

/// One side if the other is empty or the same; `None` if they differ.
fn agreed<'a>(left: &'a str, right: &'a str) -> Option<&'a str> {
    let (left, right) = (left.trim(), right.trim());
    if left.is_empty() {
        Some(right)
    } else if right.is_empty() || right == left {
        Some(left)
    } else {
        None
    }
}

fn merge(last: &mut Message, current: &Message) {
    // Calls are numbered by their place in the message they end up in.
    let first = last.tool_calls.len();
    last.tool_calls.extend(
        current
            .tool_calls
            .iter()
            .cloned()
            .zip(first..)
            .map(numbered),
    );
    last.reasoning_content = match agreed(&last.reasoning_content, &current.reasoning_content) {
        Some(one) => one.to_string(),
        None => format!(
            "{}\n\n{}",
            last.reasoning_content.trim(),
            current.reasoning_content.trim()
        ),
    };
    let left = last.reasoning_signature.trim().to_string();
    let right = current.reasoning_signature.trim();
    let signature = agreed(&left, right).unwrap_or_default().to_string();
    last.reasoning_signature.clone_from(&signature);
    if signature.is_empty() {
        last.reasoning_signature_source.clear();
        last.openai_responses_reasoning_id.clear();
        last.openai_responses_reasoning_status.clear();
        last.openai_responses_reasoning_summary = serde_json::Value::Null;
    } else if left.is_empty() {
        last.reasoning_signature_source = current.reasoning_signature_source.trim().to_string();
        last.openai_responses_reasoning_id
            .clone_from(&current.openai_responses_reasoning_id);
        last.openai_responses_reasoning_status
            .clone_from(&current.openai_responses_reasoning_status);
        last.openai_responses_reasoning_summary
            .clone_from(&current.openai_responses_reasoning_summary);
    } else if left == right {
        last.reasoning_signature_source = agreed(
            &last.reasoning_signature_source,
            &current.reasoning_signature_source,
        )
        .unwrap_or_default()
        .to_string();
        if last.openai_responses_reasoning_id.trim().is_empty() {
            last.openai_responses_reasoning_id
                .clone_from(&current.openai_responses_reasoning_id);
        }
        if last.openai_responses_reasoning_status.trim().is_empty() {
            last.openai_responses_reasoning_status
                .clone_from(&current.openai_responses_reasoning_status);
        }
        if last.openai_responses_reasoning_summary.is_null() {
            last.openai_responses_reasoning_summary
                .clone_from(&current.openai_responses_reasoning_summary);
        }
    }
}

fn numbered((mut call, place): (ToolCall, usize)) -> ToolCall {
    call.index = place as i64;
    call
}

/// Removes calls that never got a result, and results without a call.
fn trim_unanswered_calls(messages: &[Message]) -> Vec<Message> {
    let mut kept = Vec::with_capacity(messages.len());
    let mut index = 0;
    while let Some(message) = messages.get(index) {
        index += 1;
        if message.role.trim() != "assistant" || message.tool_calls.is_empty() {
            kept.push(message.clone());
            continue;
        }
        let results = messages[index..]
            .iter()
            .take_while(|m| m.role.trim() == "tool")
            .count();
        let results = &messages[index..index + results];
        index += results.len();
        let mut message = message.clone();
        message.tool_calls.retain(|call| {
            let id = call.id.trim();
            !id.is_empty() && results.iter().any(|r| r.tool_call_id.trim() == id)
        });
        if !message.tool_calls.is_empty() {
            let calls = std::mem::take(&mut message.tool_calls);
            message.tool_calls = calls.into_iter().zip(0..).map(numbered).collect();
            let ids: Vec<String> = message
                .tool_calls
                .iter()
                .map(|call| call.id.trim().to_string())
                .collect();
            kept.push(message);
            kept.extend(
                results
                    .iter()
                    .filter(|r| ids.iter().any(|id| id == r.tool_call_id.trim()))
                    .cloned(),
            );
        } else if !message.content.trim().is_empty()
            || !message.content_parts.is_empty()
            || !message.reasoning_content.trim().is_empty()
        {
            kept.push(message);
        }
    }
    kept
}

/// Only models known to see images are sent them.
fn sees_images(model_id: &str) -> bool {
    modelcontext::lookup(model_id.to_string())
        .is_ok_and(|found| found["Capability"]["SupportsVision"] == true)
}

/// Replaces images with the path of a local file, which the model can read with
/// its own tools.
pub async fn placeholder_images(messages: &mut [Message], model_id: &str, http: &reqwest::Client) {
    if sees_images(model_id) {
        return;
    }
    for message in messages {
        if !message.content_parts.iter().any(|p| p.kind() == "image") {
            continue;
        }
        for part in &mut message.content_parts {
            if part.kind() != "image" {
                continue;
            }
            let text = match local_path(part.image.as_ref(), http).await {
                Some(path) => format!(
                    "[图片文件: {path}] 用户刚刚发送了这张图片。请使用你可用的读图工具读取该文件路径来查看图片内容，不要在工作区中搜索或猜测其他图片文件。"
                ),
                None => UNAVAILABLE_IMAGE.into(),
            };
            *part = ContentPart {
                part_type: "text".into(),
                text,
                image: None,
            };
        }
        // Builders read `content` once no image part is left.
        message.content = message
            .content_parts
            .iter()
            .filter(|p| p.kind() == "text" && !p.text.trim().is_empty())
            .map(|p| p.text.as_str())
            .collect();
    }
}

async fn local_path(image: Option<&ImageContent>, http: &reqwest::Client) -> Option<String> {
    let image = image?;
    if !image.data.is_empty() {
        return write_temporary(&image.data, &image.mime_type);
    }
    let path = image.path.trim();
    if path.is_empty() {
        return None;
    }
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("data:") {
        let (header, data) = path["data:".len()..].split_once(',')?;
        let header = header.trim().to_lowercase();
        let mime = header.split(';').next().unwrap_or_default();
        let data = STANDARD.decode(data.trim()).ok()?;
        return write_temporary(&data, mime);
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let (data, mime) = download(path, http).await?;
        return write_temporary(&data, mime);
    }
    let metadata = std::fs::metadata(path).ok()?;
    (!metadata.is_dir()).then(|| path.to_string())
}

async fn download(url: &str, http: &reqwest::Client) -> Option<(Vec<u8>, &'static str)> {
    let mut response = http
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        data.extend_from_slice(&chunk);
        if data.len() > DOWNLOAD_LIMIT {
            return None;
        }
    }
    let mime = match data.as_slice() {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        [b'B', b'M', ..] => "image/bmp",
        _ => "image/png",
    };
    Some((data, mime))
}

fn write_temporary(data: &[u8], mime: &str) -> Option<String> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    if data.is_empty() {
        return None;
    }
    let extension = match mime.trim().to_lowercase().as_str() {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => "png",
    };
    let directory: PathBuf = std::env::temp_dir().join(TEMP_DIRECTORY);
    std::fs::create_dir_all(&directory).ok()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!(
        "img-{stamp}-{}-{}.{extension}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let path = directory.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&path)
        .and_then(|mut file| file.write_all(data));
    if written.is_err() {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    path.to_str().map(String::from)
}
