//! Turns a client message into what the conversation runtime acts on (Go
//! `backend/forwarder/service_intent.go`).

mod context;
pub mod model;

use std::collections::{BTreeMap, HashMap};

use cursor_proto::agent::v1::{
    AgentClientMessage, AgentMode, AgentRunRequest, ConversationAction, ConversationStateStructure,
    ExecClientControlMessage, ExecClientMessage, InteractionResponse, KvClientMessage,
    ModelDetails, PreFetchedBlob, RequestContext, RequestedModel, SubagentModelOverride,
    UserMessage, agent_client_message::Message as Payload, conversation_action::Action,
    selected_image::DataOrBlobId, subagent_model_override::Selection,
};
use prost::Message as _;

use crate::{prompt_guard, run_queue};

/// What decoding needs to know about the conversations already under way.
pub trait Session {
    /// The open stream of a request.
    fn stream(&self, request_id: &str) -> Option<Stream>;
    /// Whether this request's stream, or another request's, still runs the
    /// conversation.
    fn has_active_conversation(&self, conversation_id: &str, request_id: &str) -> bool;
    /// How the stored conversation was left. `None` when there is none or it
    /// cannot be read.
    fn saved_loop(&self, conversation_id: &str) -> Option<SavedLoop>;
    /// What the configured channel serving a model is called.
    fn channel_model_name(&self, model_id: &str) -> Option<String>;
}

/// The settings of an open stream that a follow-up action inherits.
#[derive(Clone, Debug, Default)]
pub struct Stream {
    pub conversation_id: String,
    pub model: Selected,
    pub mode: AgentMode,
    /// From the conversation the stream works on, when it has one.
    pub subagent_type_name: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SavedLoop {
    pub status: String,
    pub current_request_id: String,
}

impl SavedLoop {
    fn has_nothing_to_resume(&self) -> bool {
        match self.status.trim() {
            "" => self.current_request_id.trim().is_empty(),
            status => matches!(status, "completed" | "idle"),
        }
    }
}

/// The model choice of a turn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selected {
    pub model_id: String,
    pub model_name: String,
    pub thinking_effort: String,
    /// 0 when the client did not choose a context size.
    pub context_window_tokens: i32,
    pub max_mode: bool,
    pub subagent_overrides: BTreeMap<String, SubagentChoice>,
    pub subagent_models: Vec<RequestedModel>,
    pub subagent_model_details: Vec<ModelDetails>,
}

/// Which model a kind of subagent was told to use.
#[derive(Clone, Debug, PartialEq)]
pub enum SubagentChoice {
    Model {
        model_id: String,
        max_mode: bool,
        parameter_count: usize,
        built_in_model: bool,
        is_variant_string_representation: bool,
    },
    Inherit,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModeSource {
    #[default]
    Unknown,
    UserMessage,
    StartPlanAction,
    ExecutePlanAction,
    ConversationState,
}

impl ModeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::UserMessage => "user_message",
            Self::StartPlanAction => "start_plan_action",
            Self::ExecutePlanAction => "execute_plan_action",
            Self::ConversationState => "conversation_state",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Kind {
    /// Start a turn.
    Run,
    /// Record state; start nothing.
    #[default]
    Metadata,
    Cancel {
        reason: String,
    },
    ExecResult(Box<ExecClientMessage>),
    ExecControl(ExecClientControlMessage),
    InteractionResult(InteractionResponse),
    KvResult(KvClientMessage),
}

/// A request to compact the history, from `/summarize` or the client's button.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compaction {
    pub requested: bool,
    pub instruction: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intent {
    pub kind: Kind,
    pub request_id: String,
    pub conversation_id: String,
    pub model: Selected,
    pub custom_system_prompt: String,
    pub mode: AgentMode,
    /// The client chose `mode`; otherwise it is only a default.
    pub has_explicit_mode: bool,
    pub mode_source: ModeSource,
    pub starts_run: bool,
    pub force_new_turn: bool,
    pub prewarm: bool,
    pub subagent_type_name: String,
    pub conversation_state: Option<ConversationStateStructure>,
    pub pre_fetched_blobs: Vec<PreFetchedBlob>,
    pub user_message: Option<UserMessage>,
    pub request_context: Option<RequestContext>,
    pub mcp_tools_provided: bool,
    pub ignored_reason: &'static str,
    pub compaction: Compaction,
}

impl run_queue::Intent for Intent {
    fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    fn request_id(&self) -> &str {
        &self.request_id
    }
}

/// Why a message cannot be acted on. The text reaches the client.
#[derive(Debug, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct IntentError(String);

fn fail<T>(reason: impl Into<String>) -> Result<T, IntentError> {
    Err(IntentError(reason.into()))
}

/// Decodes one client message.
pub fn decode(
    session: &impl Session,
    request_id: &str,
    message: Option<&AgentClientMessage>,
) -> Result<Intent, IntentError> {
    let mut intent = Intent {
        request_id: request_id.trim().to_owned(),
        ..Intent::default()
    };
    let Some(payload) = message.and_then(|message| message.message.as_ref()) else {
        return fail("unsupported client message kind: ");
    };
    match payload {
        Payload::RunRequest(run) => {
            if decode_run(session, &mut intent, run)? == Outcome::Ignored {
                return Ok(intent);
            }
        }
        Payload::PrewarmRequest(prewarm) => {
            let conversation_id = prewarm.conversation_id.as_deref().unwrap_or("").trim();
            if conversation_id.is_empty() {
                return fail("conversation_id is required in prewarm_request");
            }
            let requested = prewarm.requested_model.as_ref();
            intent.model.context_window_tokens = context_window(requested)?;
            intent.kind = Kind::Run;
            intent.prewarm = true;
            intent.starts_run = true;
            intent.conversation_id = conversation_id.to_owned();
            intent.subagent_type_name = trimmed(&prewarm.subagent_type_name);
            intent.model.subagent_models = prewarm.selected_subagent_models.clone();
            intent.model.subagent_model_details = prewarm.selected_subagent_model_details.clone();
            intent.model.subagent_overrides = subagent_overrides(&prewarm.subagent_model_overrides);
            intent.request_context = context::for_prewarm(prewarm);
            intent.mcp_tools_provided = prewarm.mcp_tools.is_some();
            intent.conversation_state = prewarm.conversation_state.clone();
            intent.pre_fetched_blobs = prewarm.pre_fetched_blobs.clone();
            let chosen = state_mode(prewarm.conversation_state.as_ref());
            set_mode(&mut intent, chosen)?;
            let details = prewarm.model_details.as_ref();
            choose_model(session, &mut intent.model, requested, details);
        }
        Payload::ConversationAction(action) => decode_action(session, &mut intent, action)?,
        Payload::ExecClientMessage(result) => {
            intent.kind = Kind::ExecResult(Box::new(result.clone()));
        }
        Payload::ExecClientControlMessage(control) => {
            intent.kind = Kind::ExecControl(control.clone());
        }
        Payload::InteractionResponse(response) => {
            intent.kind = Kind::InteractionResult(response.clone());
        }
        Payload::KvClientMessage(kv) => intent.kind = Kind::KvResult(kv.clone()),
        Payload::ClientHeartbeat(_) => intent.kind = Kind::Metadata,
    }
    let action = match payload {
        Payload::ConversationAction(action) => Some(action),
        Payload::RunRequest(run) => run.action.as_ref(),
        _ => None,
    };
    intent.compaction = compaction(action, intent.user_message.as_ref());
    Ok(intent)
}

#[derive(PartialEq)]
enum Outcome {
    Decoded,
    /// Recorded as metadata and nothing more.
    Ignored,
}

fn decode_run(
    session: &impl Session,
    intent: &mut Intent,
    run: &AgentRunRequest,
) -> Result<Outcome, IntentError> {
    let conversation_id = run.conversation_id.as_deref().unwrap_or("").trim();
    if conversation_id.is_empty() {
        return fail("conversation_id is required in run_request");
    }
    let requested = run.requested_model.as_ref();
    intent.model.context_window_tokens = context_window(requested)?;
    intent.conversation_id = conversation_id.to_owned();
    intent.conversation_state = run.conversation_state.clone();
    intent.pre_fetched_blobs = run.pre_fetched_blobs.clone();
    let action = run.action.as_ref();
    intent.user_message = action.and_then(user_message).cloned();
    if let Some(message) = &mut intent.user_message {
        fill_images(message, &run.pre_fetched_blobs);
    }
    let action_context = action.and_then(context::of_action);
    intent.request_context = context::for_run(run);
    intent.mcp_tools_provided =
        run.mcp_tools.is_some() || action_context.is_some_and(|context| !context.tools.is_empty());

    // A resume with nothing to resume would otherwise start an empty turn.
    let is_resume = matches!(
        action.and_then(|action| action.action.as_ref()),
        Some(Action::ResumeAction(_))
    );
    let has_pending_calls = run
        .conversation_state
        .as_ref()
        .is_some_and(|state| !state.pending_tool_calls.is_empty());
    if is_resume
        && action_context.is_none_or(|context| context.encoded_len() == 0)
        && !has_pending_calls
        && !session.has_active_conversation(conversation_id, &intent.request_id)
        && session
            .saved_loop(conversation_id)
            .is_some_and(|saved| saved.has_nothing_to_resume())
    {
        intent.ignored_reason = "empty_resume_without_pending_continuation";
        return Ok(Outcome::Ignored);
    }

    intent.kind = Kind::Run;
    intent.starts_run = true;
    let chosen = action
        .and_then(action_mode)
        .or_else(|| message_mode(intent.user_message.as_ref()))
        .or_else(|| state_mode(run.conversation_state.as_ref()));
    set_mode(intent, chosen)?;
    intent.custom_system_prompt = prompt_guard::truncate(
        "run_request.custom_system_prompt",
        run.custom_system_prompt.as_deref().unwrap_or(""),
        prompt_guard::CUSTOM_SYSTEM_PROMPT_CHARS,
    );
    intent.subagent_type_name = trimmed(&run.subagent_type_name);
    intent.model.subagent_models = run.selected_subagent_models.clone();
    intent.model.subagent_model_details = run.selected_subagent_model_details.clone();
    intent.model.subagent_overrides = subagent_overrides(&run.subagent_model_overrides);
    let details = run.model_details.as_ref();
    choose_model(session, &mut intent.model, requested, details);
    Ok(Outcome::Decoded)
}

fn decode_action(
    session: &impl Session,
    intent: &mut Intent,
    action: &ConversationAction,
) -> Result<(), IntentError> {
    intent.user_message = user_message(action).cloned();
    intent.request_context = context::of_action(action).cloned();
    intent.starts_run = matches!(
        action.action,
        Some(
            Action::UserMessageAction(_)
                | Action::ResumeAction(_)
                | Action::SummarizeAction(_)
                | Action::StartPlanAction(_)
                | Action::ExecutePlanAction(_)
        )
    );
    intent.force_new_turn = intent.starts_run;
    let chosen = action_mode(action).or_else(|| message_mode(intent.user_message.as_ref()));
    set_mode(intent, chosen)?;
    if let Some(Action::CancelAction(cancel)) = &action.action {
        intent.kind = Kind::Cancel {
            reason: cancel.reason.trim().to_owned(),
        };
        return Ok(());
    }
    if intent.starts_run || intent.has_explicit_mode {
        if let Some(stream) = session.stream(&intent.request_id) {
            intent.conversation_id = stream.conversation_id.trim().to_owned();
            intent.model = Selected {
                model_id: stream.model.model_id.trim().to_owned(),
                model_name: stream.model.model_name.trim().to_owned(),
                thinking_effort: stream.model.thinking_effort.trim().to_owned(),
                subagent_overrides: stream
                    .model
                    .subagent_overrides
                    .iter()
                    .map(|(kind, choice)| (kind.trim().to_owned(), choice.clone()))
                    .collect(),
                ..stream.model
            };
            if !intent.has_explicit_mode && stream.mode != AgentMode::Unspecified {
                intent.mode = stream.mode;
            }
            if let Some(name) = stream.subagent_type_name {
                intent.subagent_type_name = name.trim().to_owned();
            }
        }
        if intent.conversation_id.is_empty() {
            return fail("conversation_action requires active request context");
        }
    }
    if intent.starts_run {
        intent.kind = Kind::Run;
        if intent.model.model_id.is_empty() {
            intent.model.model_id = "default".into();
        }
    }
    Ok(())
}

fn trimmed(text: &Option<String>) -> String {
    text.as_deref().unwrap_or("").trim().to_owned()
}

fn context_window(model: Option<&RequestedModel>) -> Result<i32, IntentError> {
    model::context_window_tokens(model).map_err(IntentError)
}

fn user_message(action: &ConversationAction) -> Option<&UserMessage> {
    match action.action.as_ref()? {
        Action::UserMessageAction(action) => action.user_message.as_ref(),
        Action::StartPlanAction(action) => action.user_message.as_ref(),
        _ => None,
    }
}

/// The mode an action itself asks for.
fn action_mode(action: &ConversationAction) -> Option<(i32, ModeSource)> {
    match action.action.as_ref()? {
        Action::StartPlanAction(_) => Some((AgentMode::Plan.into(), ModeSource::StartPlanAction)),
        Action::ExecutePlanAction(execute) => {
            let mode = match execute.execution_mode {
                0 => AgentMode::Agent.into(),
                mode => mode,
            };
            Some((mode, ModeSource::ExecutePlanAction))
        }
        _ => None,
    }
}

fn message_mode(message: Option<&UserMessage>) -> Option<(i32, ModeSource)> {
    let mode = message?.mode;
    (mode != 0).then_some((mode, ModeSource::UserMessage))
}

fn state_mode(state: Option<&ConversationStateStructure>) -> Option<(i32, ModeSource)> {
    let mode = state?.mode.unwrap_or_default();
    (mode != 0).then_some((mode, ModeSource::ConversationState))
}

/// Takes the chosen mode if a turn can run in it, else the agent mode.
fn set_mode(intent: &mut Intent, chosen: Option<(i32, ModeSource)>) -> Result<(), IntentError> {
    let Some((raw, source)) = chosen else {
        intent.mode = AgentMode::Agent;
        return Ok(());
    };
    match AgentMode::try_from(raw) {
        Ok(
            mode @ (AgentMode::Agent
            | AgentMode::Ask
            | AgentMode::Plan
            | AgentMode::Debug
            | AgentMode::Multitask),
        ) => {
            intent.mode = mode;
            intent.mode_source = source;
            intent.has_explicit_mode = true;
            Ok(())
        }
        other => {
            let name = other.map_or_else(|_| raw.to_string(), |mode| mode.as_str_name().into());
            fail(format!(
                "unsupported active mode: {name} (source={})",
                source.as_str()
            ))
        }
    }
}

/// Settles the model, its name and how hard it should think, from the request.
fn choose_model(
    session: &impl Session,
    selected: &mut Selected,
    requested: Option<&RequestedModel>,
    details: Option<&ModelDetails>,
) {
    let fallback = details.map_or("", |details| details.model_id.as_str());
    let requested_id = requested.map(model::model_id).unwrap_or_default();
    selected.model_id =
        first_non_blank([requested_id.as_str(), fallback]).unwrap_or_else(|| "default".into());
    selected.thinking_effort = requested.map(model::thinking_effort).unwrap_or_default();
    selected.max_mode = requested.is_some_and(|model| model.max_mode);
    selected.model_name = details
        .and_then(|details| {
            first_non_blank([
                details.display_name.as_str(),
                &details.display_name_short,
                &details.display_model_id,
                &details.model_id,
            ])
        })
        .or_else(|| session.channel_model_name(selected.model_id.trim()))
        .unwrap_or_else(|| selected.model_id.trim().to_owned());
}

fn first_non_blank<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<String> {
    values
        .into_iter()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Pasted images arrive as a blob id with the bytes sent alongside; without the
/// bytes in place they would be left out of the prompt.
fn fill_images(message: &mut UserMessage, blobs: &[PreFetchedBlob]) {
    let by_id: HashMap<&[u8], &[u8]> = blobs
        .iter()
        .filter(|blob| !blob.id.is_empty())
        .map(|blob| (blob.id.as_slice(), blob.value.as_slice()))
        .collect();
    let Some(selected) = &mut message.selected_context else {
        return;
    };
    for image in &mut selected.selected_images {
        let Some(DataOrBlobId::BlobId(id)) = &image.data_or_blob_id else {
            continue;
        };
        if !image.path.trim().is_empty() {
            continue;
        }
        if let Some(data) = by_id.get(id.as_slice()).filter(|data| !data.is_empty()) {
            image.data_or_blob_id = Some(DataOrBlobId::Data(data.to_vec()));
        }
    }
}

fn subagent_overrides(items: &[SubagentModelOverride]) -> BTreeMap<String, SubagentChoice> {
    let mut overrides = BTreeMap::new();
    for item in items {
        let kind = item.subagent_type.trim();
        if kind.is_empty() {
            continue;
        }
        let choice = match &item.selection {
            Some(Selection::Model(model)) if !model.model_id.trim().is_empty() => {
                SubagentChoice::Model {
                    model_id: model.model_id.trim().to_owned(),
                    max_mode: model.max_mode,
                    parameter_count: model.parameters.len(),
                    built_in_model: model.built_in_model,
                    is_variant_string_representation: model.is_variant_string_representation,
                }
            }
            Some(Selection::Inherit(_)) => SubagentChoice::Inherit,
            Some(Selection::Disabled(_)) => SubagentChoice::Disabled,
            _ => continue,
        };
        overrides.insert(kind.to_owned(), choice);
    }
    overrides
}

/// The instruction of a `/summarize` message; `None` if it is not one.
fn summarize_directive(text: &str) -> Option<&str> {
    match text.trim().strip_prefix("/summarize")? {
        "" => Some(""),
        rest => rest.strip_prefix(' ').map(str::trim),
    }
}

fn compaction(action: Option<&ConversationAction>, message: Option<&UserMessage>) -> Compaction {
    let typed = message.and_then(|message| {
        let text = message.text.trim();
        if !text.is_empty() {
            return summarize_directive(text);
        }
        // Picking the command from the menu leaves the text empty.
        message
            .selected_context
            .as_ref()?
            .cursor_commands
            .iter()
            .find(|command| {
                command
                    .name
                    .trim()
                    .eq_ignore_ascii_case("glass-action-summarize")
                    || summarize_directive(&command.content).is_some()
            })
            .map(|command| summarize_directive(&command.content).unwrap_or(""))
    });
    Compaction {
        requested: typed.is_some()
            || matches!(
                action.and_then(|action| action.action.as_ref()),
                Some(Action::SummarizeAction(_))
            ),
        instruction: typed.unwrap_or("").to_owned(),
    }
}
