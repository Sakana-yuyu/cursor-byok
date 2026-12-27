//! What is kept of a conversation on disk (Go `backend/forwarder`: `types.go`
//! and `file_store.go`).

mod replay;
pub mod state;
pub(crate) mod store;
pub mod transcript;
pub(crate) mod wire;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use cursor_proto::agent::v1::{McpToolDefinition, PlanRegistryEntry, RequestContext, TodoItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};

pub use replay::without_canceled_turns;
pub use store::{ConversationFileStore, StoreError};
pub use wire::Timestamp;

const SCHEMA_VERSION: i64 = 1;
const INTERRUPTED: &str = "interrupted";

/// One thing that happened in a conversation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    pub seq: i64,
    pub turn_seq: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    pub role: String,
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tool_call_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent_tool_call_id: String,
    /// Kept as written, so that key order and number spelling survive.
    pub payload: Option<Box<RawValue>>,
    pub created_at: Timestamp,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Metadata {
    #[serde(rename = "type")]
    kind: String,
    value: Option<serde_json::Map<String, Value>>,
}

impl Metadata {
    fn text(&self, key: &str) -> &str {
        let value = self.value.as_ref().and_then(|value| value.get(key));
        value.and_then(Value::as_str).unwrap_or("").trim()
    }
}

impl HistoryEntry {
    /// The payload read as `T`; `None` if it is missing or of another shape.
    fn payload_as<T: for<'de> Deserialize<'de>>(&self) -> Option<T> {
        serde_json::from_str(self.payload.as_ref()?.get()).ok()
    }

    /// The tool call this entry belongs to, or "".
    fn call_id(&self) -> String {
        let id = self.tool_call_id.trim();
        if !id.is_empty() || !matches!(self.kind.trim(), "tool_call" | "tool_result") {
            return id.to_owned();
        }
        let payload: Option<Value> = self.payload_as();
        let id = payload
            .as_ref()
            .and_then(|payload| payload["tool_call_id"].as_str());
        id.unwrap_or("").trim().to_owned()
    }

    /// Whether it is of this request's turn. A turn number of 0 on either side
    /// matches any turn.
    fn belongs_to(&self, request_id: &str, turn_seq: i64) -> bool {
        self.request_id.trim() == request_id
            && !(turn_seq > 0 && self.turn_seq > 0 && self.turn_seq != turn_seq)
    }
}

/// The last request the provider saw, for prompt cache checks.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestPrefix {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model_call_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub openai_endpoint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub prompt_tokens_total: i64,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub replay_message_count: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub canonical_body_hash: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub frontier_hash: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub frontier_path: String,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub breakpoint_count: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub expected_cache_read: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub previous_frontier_matched: bool,
    pub updated_at: Timestamp,
}

/// How the last provider call ended.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderCall {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model_call_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error_text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub degraded: String,
    pub updated_at: Timestamp,
}

/// A conversation: `state.json`, plus the entries from `context.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConversationFile {
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub schema_version: i64,
    pub conversation_id: String,
    pub root_conversation_id: String,
    pub parent_conversation_id: String,
    pub parent_tool_call_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subagent_type_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent_transcripts_folder: String,
    pub mode: String,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub context_version: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_loop_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_loop_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_request_id: String,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub current_turn_seq: i64,
    #[serde(skip_serializing_if = "wire::is_zero_u32")]
    pub token_details_used_tokens: u32,
    #[serde(skip_serializing_if = "wire::is_zero_u32")]
    pub token_details_max_tokens: u32,
    /// The compressed view the stored usage was measured on.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token_details_usage_view: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_compaction_pending: bool,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub auto_compaction_prompt_tokens: i64,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub auto_compaction_reserve_tokens: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub auto_compaction_triggered_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub auto_compaction_source_model_call_id: String,
    /// What the provider counted for the last full request, to anchor estimates.
    #[serde(skip_serializing_if = "wire::is_zero_u32")]
    pub usage_anchor_tokens: u32,
    #[serde(skip_serializing_if = "wire::is_zero")]
    pub usage_anchor_message_count: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_plan_text: String,
    #[serde(
        skip_serializing_if = "BTreeMap::is_empty",
        serialize_with = "wire::write_plans",
        deserialize_with = "wire::read_plans"
    )]
    pub current_plans: BTreeMap<String, PlanRegistryEntry>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "wire::write_tools",
        deserialize_with = "wire::read_tools"
    )]
    pub mcp_tools: Vec<McpToolDefinition>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mcp_tools_initialized: bool,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "wire::or_default"
    )]
    pub last_activated_skills: Vec<String>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "wire::write_todos",
        deserialize_with = "wire::read_todos"
    )]
    pub current_todos: Vec<TodoItem>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "wire::write_bytes",
        deserialize_with = "wire::read_bytes"
    )]
    pub imported_turn_ids: Vec<Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_request_prefix: Option<RequestPrefix>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_provider_call: Option<ProviderCall>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub next_turn_seq: i64,
    pub next_entry_seq: i64,
    /// Stored apart, in `context.json`.
    #[serde(skip)]
    pub entries: Vec<HistoryEntry>,
}

impl ConversationFile {
    fn new(conversation_id: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            conversation_id: conversation_id.to_owned(),
            root_conversation_id: conversation_id.to_owned(),
            next_turn_seq: 1,
            next_entry_seq: 1,
            created_at: Timestamp::now(),
            ..Self::default()
        }
    }

    fn highest_seq(&self) -> i64 {
        self.entries.iter().map(|entry| entry.seq).fold(0, i64::max)
    }

    /// Adds entries, numbering those without a number, and returns them as
    /// stored.
    pub(crate) fn append(&mut self, entries: Vec<HistoryEntry>) -> Vec<HistoryEntry> {
        if entries.is_empty() {
            return Vec::new();
        }
        let now = Timestamp::now();
        let start = self.entries.len();
        let mut highest_turn = self.next_turn_seq - 1;
        for mut entry in entries {
            if entry.created_at.is_zero() {
                entry.created_at = now;
            }
            if entry.seq <= 0 {
                entry.seq = self.next_entry_seq;
                self.next_entry_seq += 1;
            } else if entry.seq >= self.next_entry_seq {
                self.next_entry_seq = entry.seq + 1;
            }
            highest_turn = highest_turn.max(entry.turn_seq);
            self.entries.push(entry);
        }
        self.next_turn_seq = self.next_turn_seq.max(highest_turn + 1);
        if self.created_at.is_zero() {
            self.created_at = now;
        }
        self.updated_at = now;
        self.context_version = self.highest_seq();
        self.entries[start..].to_vec()
    }

    /// Takes over what `source` knows about itself; entries stay. The plan and
    /// to-do list are not taken: writing recomputes them from the entries.
    fn merge_metadata(&mut self, source: &ConversationFile) {
        let replace = |target: &mut String, value: &str| {
            if !value.trim().is_empty() {
                *target = value.trim().to_owned();
            }
        };
        replace(&mut self.conversation_id, &source.conversation_id);
        replace(&mut self.root_conversation_id, &source.root_conversation_id);
        self.parent_conversation_id = source.parent_conversation_id.trim().to_owned();
        self.parent_tool_call_id = source.parent_tool_call_id.trim().to_owned();
        self.subagent_type_name = source.subagent_type_name.trim().to_owned();
        let folder = transcripts_folder(&source.agent_transcripts_folder);
        replace(&mut self.agent_transcripts_folder, &folder);
        replace(&mut self.mode, &source.mode);
        self.token_details_used_tokens = source.token_details_used_tokens;
        self.token_details_usage_view = source.token_details_usage_view.clone();
        self.usage_anchor_tokens = source.usage_anchor_tokens;
        self.usage_anchor_message_count = source.usage_anchor_message_count;
        if source.token_details_max_tokens > 0 {
            self.token_details_max_tokens = source.token_details_max_tokens;
        }
        self.auto_compaction_pending = source.auto_compaction_pending;
        self.auto_compaction_prompt_tokens = source.auto_compaction_prompt_tokens;
        self.auto_compaction_reserve_tokens = source.auto_compaction_reserve_tokens;
        self.auto_compaction_triggered_at = source.auto_compaction_triggered_at.clone();
        self.auto_compaction_source_model_call_id =
            source.auto_compaction_source_model_call_id.clone();
        self.mcp_tools = source.mcp_tools.clone();
        self.mcp_tools_initialized = source.mcp_tools_initialized;
        self.imported_turn_ids = source.imported_turn_ids.clone();
        self.latest_request_prefix = source.latest_request_prefix.clone();
        self.last_provider_call = source.last_provider_call.clone();
        if !source.created_at.is_zero()
            && (self.created_at.is_zero() || source.created_at < self.created_at)
        {
            self.created_at = source.created_at;
        }
        if !source.updated_at.is_zero() && source.updated_at > self.updated_at {
            self.updated_at = source.updated_at;
        }
        self.next_turn_seq = self.next_turn_seq.max(source.next_turn_seq);
        self.next_entry_seq = self.next_entry_seq.max(source.next_entry_seq);
        self.current_loop_id = source.current_loop_id.trim().to_owned();
        self.current_loop_status = source.current_loop_status.trim().to_owned();
        self.current_request_id = source.current_request_id.trim().to_owned();
        self.current_turn_seq = source.current_turn_seq;
    }

    /// Fills in what an older or hand-edited file may lack and settles the state
    /// of the turn under way.
    fn normalize(&mut self, conversation_id: &str) {
        self.schema_version = SCHEMA_VERSION;
        if self.conversation_id.trim().is_empty() {
            self.conversation_id = conversation_id.to_owned();
        }
        if self.root_conversation_id.trim().is_empty() {
            self.root_conversation_id = self.conversation_id.clone();
        }
        if self.next_turn_seq <= 0 {
            self.next_turn_seq = 1;
        }
        if self.next_entry_seq <= 0 {
            self.next_entry_seq = 1;
        }
        self.agent_transcripts_folder = transcripts_folder(&self.agent_transcripts_folder);
        if self.agent_transcripts_folder.is_empty() {
            self.agent_transcripts_folder = folder_from_entries(&self.entries);
        }
        for entry in &self.entries {
            if entry.seq >= self.next_entry_seq {
                self.next_entry_seq = entry.seq + 1;
            }
            if entry.turn_seq >= self.next_turn_seq {
                self.next_turn_seq = entry.turn_seq + 1;
            }
            let at = entry.created_at;
            if self.created_at.is_zero() || (!at.is_zero() && at < self.created_at) {
                self.created_at = at;
            }
            if !at.is_zero() && at > self.updated_at {
                self.updated_at = at;
            }
        }
        if self.created_at.is_zero() {
            self.created_at = Timestamp::now();
        }
        if self.updated_at.is_zero() {
            self.updated_at = self.created_at;
        }
        self.derive_loop_state();
    }

    fn has_entry_of(&self, request_id: &str, turn_seq: i64) -> bool {
        let request_id = request_id.trim();
        !request_id.is_empty()
            && self
                .entries
                .iter()
                .any(|entry| entry.belongs_to(request_id, turn_seq))
    }

    /// Works out from the entries which request is current and how far it got.
    pub(crate) fn derive_loop_state(&mut self) {
        self.schema_version = SCHEMA_VERSION;
        self.context_version = self.highest_seq();
        let mut fallback = non_blank(&self.current_loop_status, "idle");
        let mut request_id = self.current_request_id.trim().to_owned();
        let mut turn_seq = self.current_turn_seq;
        if !request_id.is_empty() && !self.has_entry_of(&request_id, turn_seq) {
            request_id.clear();
            turn_seq = 0;
            fallback = "idle".into();
        }
        if request_id.is_empty() {
            let last = self
                .entries
                .iter()
                .rfind(|entry| !entry.request_id.trim().is_empty());
            if let Some(entry) = last {
                request_id = entry.request_id.trim().to_owned();
                turn_seq = entry.turn_seq;
            }
        }
        self.current_loop_status = self.request_status(&request_id, turn_seq, fallback);
        self.current_turn_seq = turn_seq;
        if !request_id.is_empty() {
            self.current_loop_id = format!("{turn_seq}:{request_id}");
        }
        self.current_request_id = request_id;
    }

    fn request_status(&self, request_id: &str, turn_seq: i64, fallback: String) -> String {
        if request_id.is_empty() {
            return fallback;
        }
        let mut open_calls = std::collections::HashSet::new();
        let mut ended = "";
        let mut active = false;
        for entry in &self.entries {
            if !entry.belongs_to(request_id, turn_seq) {
                continue;
            }
            match entry.kind.trim() {
                "tool_call" => {
                    active = true;
                    let id = entry.call_id();
                    open_calls.insert(if id.is_empty() {
                        format!("entry:{}", entry.seq)
                    } else {
                        id
                    });
                }
                "tool_result" => {
                    active = true;
                    open_calls.remove(&entry.call_id());
                }
                "assistant_text" | "prompt_context" | "request_context" | "user_message" => {
                    active = true;
                }
                "metadata" => {
                    let Some(metadata) = entry.payload_as::<Metadata>() else {
                        continue;
                    };
                    match metadata.kind.trim() {
                        "turn_completed" => ended = "completed",
                        "provider_error" => ended = "provider_error",
                        "failed" => ended = "failed",
                        // An interrupted turn keeps its partial output in what
                        // the model sees; a canceled one does not.
                        "control" => match metadata.text("status") {
                            "canceled" => ended = "canceled",
                            INTERRUPTED => ended = INTERRUPTED,
                            _ => {}
                        },
                        "run_request" => active = true,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if !ended.is_empty() {
            ended.to_owned()
        } else if !open_calls.is_empty() {
            "waiting_tool".to_owned()
        } else if active {
            "running".to_owned()
        } else {
            fallback
        }
    }
}

fn non_blank(text: &str, fallback: &str) -> String {
    match text.trim() {
        "" => fallback.to_owned(),
        text => text.to_owned(),
    }
}

/// The path if it is an absolute `agent-transcripts` directory, else "".
fn transcripts_folder(path: &str) -> String {
    let path = Path::new(path.trim());
    if !path.is_absolute() {
        return String::new();
    }
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    if cleaned.file_name() != Some("agent-transcripts".as_ref()) {
        return String::new();
    }
    cleaned.to_string_lossy().into_owned()
}

impl ConversationFile {
    /// The MCP tools the conversation can call, each name once, in the order
    /// first seen, with the last definition of a name standing. The tools
    /// the client last told about win when it did; otherwise they are read
    /// out of the request contexts the history holds.
    pub fn mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, String> {
        let mut order: Vec<String> = Vec::new();
        let mut by_name: BTreeMap<String, McpToolDefinition> = BTreeMap::new();
        let mut add = |definition: &McpToolDefinition| {
            let name = definition.name.trim().to_string();
            if name.is_empty() {
                return;
            }
            if !by_name.contains_key(&name) {
                order.push(name.clone());
            }
            by_name.insert(name, definition.clone());
        };
        if self.mcp_tools_initialized {
            self.mcp_tools.iter().for_each(&mut add);
        } else {
            for entry in &self.entries {
                if entry.kind.trim() != "request_context" {
                    continue;
                }
                let Some(payload) = &entry.payload else {
                    continue;
                };
                if payload.get().is_empty() {
                    continue;
                }
                let decoded: Result<RequestContext, String> =
                    serde_json::from_str::<Value>(payload.get())
                        .map_err(|e| e.to_string())
                        .and_then(|value| {
                            cursor_proto::from_json(value).map_err(|e| e.to_string())
                        });
                let context = decoded
                    .map_err(|error| format!("decode request context MCP tools: {error}"))?;
                context.tools.iter().for_each(&mut add);
            }
        }
        Ok(order
            .into_iter()
            .filter_map(|name| by_name.remove(&name))
            .collect())
    }
}

/// The transcripts folder the client named in a request context.
fn folder_from_entries(entries: &[HistoryEntry]) -> String {
    entries
        .iter()
        .filter(|entry| entry.kind.trim() == "request_context")
        .filter_map(|entry| {
            let context: RequestContext =
                cursor_proto::from_json(entry.payload_as::<Value>()?).ok()?;
            let folder = transcripts_folder(&context.env?.agent_transcripts_folder);
            (!folder.is_empty()).then_some(folder)
        })
        .next()
        .unwrap_or_default()
}
