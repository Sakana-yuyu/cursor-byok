//! What decides whether an image needs reading again: cache keys, the archive
//! of what was read in a conversation (kept in a file so a restart still
//! finds it), the rules for which URLs may be fetched, and the instruction
//! given to the model that reads images.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::go_url;
use crate::history::Timestamp;
use crate::history::store::write_atomic;
use crate::mcp_provider_tools::extract_tool_name;
use crate::model::types::{ContentPart, ImageContent, Message};
use crate::skill_store::go_lower;

/// The archive holds this many entries; past it everything is dropped.
pub const ARCHIVE_MAX_ENTRIES: usize = 1024;
pub const ARCHIVE_FILE_NAME: &str = "vision-archive.json";
/// Readings kept per request before the least recently used go.
pub const CACHE_LIMIT: usize = 512;

fn part_kind(part: &ContentPart) -> String {
    match go_lower(part.part_type.trim()).as_str() {
        "" => "text".into(),
        other => other.into(),
    }
}

fn is_image_part(part: &ContentPart) -> bool {
    part_kind(part) == "image"
}

pub fn message_has_image(message: &Message) -> bool {
    message.content_parts.iter().any(is_image_part)
}

pub fn messages_contain_image(messages: &[Message]) -> bool {
    messages.iter().any(message_has_image)
}

/// How many images carry bytes or a path.
pub fn count_resolvable_image_parts(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.content_parts)
        .filter(|part| is_image_part(part))
        .filter_map(|part| part.image.as_ref())
        .filter(|image| !image.data.is_empty() || !image.path.trim().is_empty())
        .count()
}

/// The text parts of a message as one text.
pub fn collapse_text_parts(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter(|part| part_kind(part) == "text" && !part.text.trim().is_empty())
        .map(|part| part.text.as_str())
        .collect()
}

/// The tools without the one called `name`; a descriptor whose name cannot be
/// read stays.
pub fn filter_tool_descriptor_by_name(tools: &[String], name: &str) -> Vec<String> {
    if tools.is_empty() || name.trim().is_empty() {
        return tools.to_vec();
    }
    tools
        .iter()
        .filter(|tool| !extract_tool_name(tool).is_ok_and(|found| found == name))
        .cloned()
        .collect()
}

/// The name shown for the image-reading model.
pub fn resolve_model_name(model_names: &HashMap<String, String>, vision_id: &str) -> String {
    match model_names.get(vision_id).map(|n| n.trim()) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => vision_id.to_string(),
    }
}

/// The instruction for the image-reading model: `describe`, `ocr`, or both.
pub fn build_prompt(mode: &str, question: &str, user_context: &str) -> String {
    let mut core = String::new();
    match mode {
        "describe" => core.push_str("请对这张图片进行结构化描述：包括主体内容、布局、颜色、明显文字的位置，以及画面传达的关键信息。"),
        "ocr" => core.push_str("你是精确的读图助手。请完整抄录图片中的全部可见文字（含中文、英文、数字、符号、表格）。按原样输出，不要翻译，不要总结，不要加解释。表格请用 Markdown 表格输出。若几乎无文字，再简短说明画面内容。"),
        _ => {
            core.push_str("请按以下两点输出这张图片的内容：\n");
            core.push_str("1. 画面描述：主体内容、布局、颜色、UI 结构或场景，以及画面传达的关键信息。\n");
            core.push_str("2. 文字抄录（OCR）：完整抄录图中所有可见文字（含中文、英文、数字、符号）；表格用 Markdown 表格输出。若无文字则跳过此项。\n");
            core.push_str("不要编造图中不存在的内容。");
        }
    }
    core.push_str("\n\n请特别关注图片中用户圈画、框选、箭头、高亮或标注的区域，优先详细描述这些区域的内容与文字，这些往往是用户最关心的部分。");
    let user_context = user_context.trim();
    if !user_context.is_empty() {
        core.push_str(&format!(
            "\n\n用户随这张图片提出的需求是：\n{user_context}\n请结合该需求，重点描述图片中与需求相关的内容。"
        ));
    }
    let question = question.trim();
    if !question.is_empty() {
        core.push_str(&format!(
            "\n\n针对这张图片，请额外回答以下问题：\n{question}"
        ));
    }
    core
}

/// Whether an address is one an image may not be fetched from: loopback,
/// private, link-local, unspecified or multicast.
pub fn is_private_or_reserved_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 224 && o[1] == 0 && o[2] == 0)
                || v4.is_unspecified()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            v6.is_loopback()
                || o[0] & 0xfe == 0xfc
                || (o[0] == 0xfe && o[1] & 0xc0 == 0x80)
                || (o[0] == 0xff && o[1] & 0x0f == 2)
                || v6.is_unspecified()
                || o[0] == 0xff
        }
    }
}

/// An image URL must be public `http` or `https`: no user, a host, and a
/// host that is not an internal address.
pub fn validate_image_url(raw: &str) -> Result<(), String> {
    let parsed = go_url::parse(raw.trim())
        .map_err(|e| format!("fetch image url failed: invalid url: {e}"))?;
    if parsed.scheme != "http" && parsed.scheme != "https" {
        return Err(format!(
            "fetch image url failed: scheme {:?} is not allowed",
            parsed.scheme
        ));
    }
    if parsed.has_user {
        return Err("fetch image url failed: url must not contain userinfo".into());
    }
    if parsed.host.is_empty() {
        return Err("fetch image url failed: url host is empty".into());
    }
    let hostname = String::from_utf8_lossy(&parsed.hostname()).into_owned();
    if let Ok(ip) = hostname.trim().parse::<IpAddr>()
        && is_private_or_reserved_ip(ip)
    {
        return Err(format!(
            "fetch image url failed: host {hostname:?} is a private or reserved address"
        ));
    }
    Ok(())
}

/// What to do to get the image bytes for the reading model.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageSource {
    /// Use as it is: it has bytes, or a local path to read later.
    Ready(ImageContent),
    /// Download this URL first.
    Fetch(String),
}

pub fn build_image_content(image: Option<&ImageContent>) -> Result<ImageSource, String> {
    let image = image.ok_or("image content is required")?;
    if !image.data.is_empty() {
        return Ok(ImageSource::Ready(image.clone()));
    }
    let path = image.path.trim();
    if path.is_empty() {
        return Err("image content is missing data and path".into());
    }
    if !path.starts_with("http://") && !path.starts_with("https://") {
        return Ok(ImageSource::Ready(image.clone()));
    }
    Ok(ImageSource::Fetch(path.to_string()))
}

/// The key for a reading within one request; none for an image without bytes.
pub fn cache_key(request_id: &str, image: Option<&ImageContent>) -> String {
    let Some(image) = image.filter(|i| !i.data.is_empty()) else {
        return String::new();
    };
    let sum = Sha256::digest(&image.data);
    format!("{}#{}", request_id.trim(), hex::encode(&sum[..12]))
}

/// The key under which what was read in an image is kept for a conversation.
/// The same image gets the same key whether it arrives with bytes or, after
/// the history is restored, only a path.
pub fn archive_keys(conversation_id: &str, image: Option<&ImageContent>) -> Vec<String> {
    let Some(image) = image else {
        return Vec::new();
    };
    let prefix = conversation_id.trim();
    if prefix.is_empty() {
        return Vec::new();
    }
    if !image.data.is_empty() {
        return vec![format!(
            "{prefix}#{}",
            hex::encode(Sha256::digest(&image.data))
        )];
    }
    let path = image.path.trim();
    if path.is_empty() {
        return Vec::new();
    }
    if !path.starts_with("http://")
        && !path.starts_with("https://")
        && let Ok(data) = std::fs::read(path)
        && !data.is_empty()
    {
        return vec![format!("{prefix}#{}", hex::encode(Sha256::digest(&data)))];
    }
    vec![format!(
        "{prefix}#p:{}",
        hex::encode(Sha256::digest(path.as_bytes()))
    )]
}

/// A least-recently-used cache of readings.
#[derive(Debug, Default)]
pub struct ReadingCache {
    entries: HashMap<String, (String, Option<String>)>,
    order: VecDeque<String>,
    limit: usize,
}

impl ReadingCache {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Default::default()
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn order(&self) -> Vec<String> {
        self.order.iter().cloned().collect()
    }

    fn touch(&mut self, key: &str) {
        if let Some(index) = self.order.iter().position(|k| k == key) {
            self.order.remove(index);
        }
        self.order.push_back(key.to_string());
    }

    pub fn get(&mut self, key: &str) -> Option<(String, Option<String>)> {
        let entry = self.entries.get(key)?.clone();
        self.touch(key);
        Some(entry)
    }

    pub fn put(&mut self, key: &str, text: String, error: Option<String>) {
        if !self.entries.contains_key(key) {
            self.order.push_back(key.to_string());
        }
        self.entries.insert(key.to_string(), (text, error));
        while self.entries.len() > self.limit && !self.order.is_empty() {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ArchiveEntry {
    text: String,
    at: Timestamp,
}

#[derive(Serialize, Deserialize)]
struct DiskEntry {
    #[serde(default)]
    text: String,
    #[serde(default)]
    at: Timestamp,
}

#[derive(Serialize, Deserialize, Default)]
struct DiskFile {
    #[serde(default, deserialize_with = "or_default")]
    entries: BTreeMap<String, DiskEntry>,
}

fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// What was read in the images of each conversation.
#[derive(Debug)]
pub struct VisionArchive {
    root: PathBuf,
    entries: HashMap<String, ArchiveEntry>,
    loaded: HashSet<String>,
    limit: usize,
}

impl VisionArchive {
    /// `root` holds one folder per conversation.
    pub fn new(root: impl Into<PathBuf>, limit: usize) -> Self {
        Self {
            root: root.into(),
            entries: HashMap::new(),
            loaded: HashSet::new(),
            limit,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn path(&self, conversation_id: &str) -> Option<PathBuf> {
        let id = conversation_id.trim();
        (!id.is_empty()).then(|| self.root.join(id).join(ARCHIVE_FILE_NAME))
    }

    /// Reads the conversation's file once; a missing or damaged file counts
    /// as an empty archive.
    fn ensure_loaded(&mut self, conversation_id: &str) {
        let id = conversation_id.trim();
        let Some(path) = self.path(id) else {
            return;
        };
        if !self.loaded.insert(id.to_string()) {
            return;
        }
        let Ok(data) = std::fs::read(&path) else {
            return;
        };
        let Ok(file) = serde_json::from_slice::<DiskFile>(&data) else {
            return;
        };
        for (hash, entry) in file.entries {
            if entry.text.trim().is_empty() {
                continue;
            }
            self.entries.insert(
                format!("{id}#{hash}"),
                ArchiveEntry {
                    text: entry.text.trim().to_string(),
                    at: entry.at,
                },
            );
        }
    }

    fn persist(&self, conversation_id: &str) {
        let id = conversation_id.trim();
        let Some(path) = self.path(id) else {
            return;
        };
        let prefix = format!("{id}#");
        let entries: BTreeMap<String, DiskEntry> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                key.strip_prefix(&prefix).map(|hash| {
                    (
                        hash.to_string(),
                        DiskEntry {
                            text: entry.text.clone(),
                            at: entry.at,
                        },
                    )
                })
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let Ok(body) = serde_json::to_vec(&DiskFile { entries }) else {
            return;
        };
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let _ = write_atomic(&path, &body);
    }

    /// The reading kept for the first of the keys that has one.
    pub fn lookup(&mut self, conversation_id: &str, keys: &[String]) -> Option<String> {
        if keys.is_empty() {
            return None;
        }
        self.ensure_loaded(conversation_id);
        keys.iter()
            .filter_map(|key| self.entries.get(key))
            .find(|entry| !entry.text.trim().is_empty())
            .map(|entry| entry.text.clone())
    }

    /// Keeps a reading under every key of the image, and writes the file.
    pub fn store(&mut self, conversation_id: &str, keys: &[String], text: &str, now: Timestamp) {
        if keys.is_empty() || text.trim().is_empty() {
            return;
        }
        if self.limit > 0 && self.entries.len() >= self.limit {
            self.entries.clear();
            self.loaded.clear();
        }
        let entry = ArchiveEntry {
            text: text.trim().to_string(),
            at: now,
        };
        for key in keys {
            self.entries.insert(key.clone(), entry.clone());
        }
        self.persist(conversation_id);
    }

    /// Whether every image of the messages has been read before, and there is
    /// at least one.
    pub fn all_archived(&mut self, conversation_id: &str, messages: &[Message]) -> bool {
        let mut found = false;
        for part in messages.iter().flat_map(|m| &m.content_parts) {
            let Some(image) = part.image.as_ref().filter(|_| is_image_part(part)) else {
                continue;
            };
            if image.data.is_empty() && image.path.trim().is_empty() {
                continue;
            }
            found = true;
            let keys = archive_keys(conversation_id, Some(image));
            if self.lookup(conversation_id, &keys).is_none() {
                return false;
            }
        }
        found
    }

    /// The messages with each image replaced by what was read in it.
    pub fn replace_from_archive(
        &mut self,
        conversation_id: &str,
        messages: &[Message],
    ) -> Vec<Message> {
        messages
            .iter()
            .map(|message| {
                if !message_has_image(message) {
                    return message.clone();
                }
                let mut parts = Vec::with_capacity(message.content_parts.len());
                for part in &message.content_parts {
                    if is_image_part(part)
                        && let Some(image) = &part.image
                    {
                        let keys = archive_keys(conversation_id, Some(image));
                        if let Some(text) = self.lookup(conversation_id, &keys) {
                            parts.push(ContentPart {
                                part_type: "text".into(),
                                text,
                                image: None,
                            });
                            continue;
                        }
                    }
                    parts.push(part.clone());
                }
                let mut next = message.clone();
                next.content = collapse_text_parts(&parts);
                next.content_parts = parts;
                next
            })
            .collect()
    }
}
