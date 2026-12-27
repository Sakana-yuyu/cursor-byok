//! Picks a channel for each model call, and moves on when one fails.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cursor_core::routing;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use super::channel::{Bound, ResolvedChannel, bind, downgrade};
use super::messages;
use super::send::{self, SendError, Timeouts};
use super::types::{ModelEvent, StreamRequest};

const MAX_ATTEMPTS: usize = 6;
const RETRY_BUDGET: Duration = Duration::from_secs(45);
const RETRY_DELAYS: [u64; 5] = [1, 2, 5, 10, 20];
const MAX_IDLE_RETRIES: u32 = 2;
/// A healthy provider answers well within this, so retries wait no longer.
const IDLE_RETRY_TIMEOUT: Duration = Duration::from_secs(45);
const IDLE_RETRY_DELAY: Duration = Duration::from_secs(2);
const LANE_WAIT: Duration = Duration::from_secs(30);
const AFFINITY_TTL: Duration = Duration::from_secs(5 * 60);
/// Failures further apart than this do not count as consecutive.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);
const MINUTE: Duration = Duration::from_secs(60);

/// Where the channels come from.
pub trait Resolver: Send + Sync {
    /// The channels serving a model, in configured order.
    fn channels(&self, model_id: &str) -> Result<Vec<ResolvedChannel>, String>;

    /// Zero means the default.
    fn idle_timeout(&self) -> Duration {
        Duration::ZERO
    }

    /// The routing policy, if one is configured.
    fn routing_policy(&self) -> Option<Value> {
        None
    }

    /// What is known about a channel's latency and cost, for ranking.
    fn candidate_metrics(&self, _channel_id: &str) -> Option<Value> {
        None
    }

    fn record_decision(&self, _decision: Value) {}
}

/// Performs one call on one channel.
pub trait Provider: Send + Sync {
    fn stream(
        &self,
        bound: &Bound,
        timeouts: Timeouts,
        sink: &mut (dyn FnMut(ModelEvent) + Send),
    ) -> impl Future<Output = Result<(), SendError>> + Send;
}

impl Provider for send::Client {
    async fn stream(
        &self,
        bound: &Bound,
        timeouts: Timeouts,
        sink: &mut (dyn FnMut(ModelEvent) + Send),
    ) -> Result<(), SendError> {
        send::Client::stream(self, &bound.request, &bound.channel, timeouts, sink).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("{0}")]
    Channels(String),
    #[error("no available channel for model {0:?}")]
    NoChannel(String),
    /// Every channel with a concurrency limit stayed busy.
    #[error("key lane queue timeout")]
    Busy,
    #[error(
        "model {model:?} not found at provider (404)：请检查模型名或中转站是否支持该模型（{source}）"
    )]
    NotFound {
        model: String,
        source: Box<SendError>,
    },
    /// A call to `channel_id` failed.
    #[error("{source}")]
    Send {
        channel_id: String,
        source: Box<SendError>,
    },
}

#[derive(Debug, Clone, Copy)]
struct Health {
    cooldown_until: Instant,
    version: u64,
    failures: u32,
    last_failure: Instant,
}

struct Lane {
    limit: usize,
    busy: usize,
    queue: VecDeque<oneshot::Sender<Slot>>,
}

#[derive(Default)]
struct State {
    health: HashMap<String, Health>,
    version: u64,
    /// Conversation and model to the channel that last answered.
    affinity: HashMap<(String, String), (String, Instant)>,
    lanes: HashMap<String, Lane>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One stream's place on a key, given back when dropped.
struct Slot {
    state: Shared,
    key: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if let Some(lane) = state.lanes.get_mut(&self.key) {
            lane.busy = lane.busy.saturating_sub(1);
        }
        drop(state);
        grant(&self.state, &self.key);
    }
}

/// Hands free places to the waiters, oldest first.
fn grant(shared: &Shared, key: &str) {
    loop {
        let waiter = {
            let mut state = lock(shared);
            let Some(lane) = state.lanes.get_mut(key) else {
                return;
            };
            if lane.busy >= lane.limit || lane.queue.is_empty() {
                if lane.busy == 0 && lane.queue.is_empty() {
                    state.lanes.remove(key);
                }
                return;
            }
            lane.busy += 1;
            lane.queue.pop_front()
        };
        if let Some(waiter) = waiter {
            // A waiter that gave up drops the slot here, which frees it again.
            let slot = Slot {
                state: shared.clone(),
                key: key.to_string(),
            };
            drop(waiter.send(slot));
        }
    }
}

/// `None` when the key stayed full.
async fn acquire(shared: &Shared, key: &str, limit: usize) -> Option<Option<Slot>> {
    if limit == 0 {
        return Some(None);
    }
    let receiver = {
        let mut state = lock(shared);
        let lane = state.lanes.entry(key.to_string()).or_insert_with(|| Lane {
            limit,
            busy: 0,
            queue: VecDeque::new(),
        });
        lane.limit = limit;
        let (sender, receiver) = oneshot::channel();
        lane.queue.push_back(sender);
        receiver
    };
    grant(shared, key);
    let slot = timeout(LANE_WAIT, receiver).await.ok()?.ok()?;
    Some(Some(slot))
}

fn status_of(error: &SendError) -> Option<(u16, Option<Duration>)> {
    match error {
        SendError::Status {
            status,
            retry_after,
            ..
        } => Some((*status, *retry_after)),
        SendError::Interrupted(cause) | SendError::ReconnectsExhausted(cause) => status_of(cause),
        SendError::ReplayUnsafe { source, .. } => status_of(source),
        _ => None,
    }
}

/// Whether sending the same request again cannot help.
fn is_permanent(error: &SendError) -> bool {
    const OVERFLOW: [&str; 7] = [
        "context_too_large",
        "context_length_exceeded",
        "maximum context length",
        "exceeds the context window",
        "exceeds context window",
        "prompt is too long",
        "model_context_window_exceeded",
    ];
    let message = error.to_string().to_lowercase();
    if OVERFLOW.iter().any(|marker| message.contains(marker)) {
        return true;
    }
    match error {
        SendError::Status { status, body, .. } => {
            // Some gateways answer this to valid requests now and then.
            let flaky = *status == 400 && body.contains("Invalid request for the selected model");
            !flaky && !matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 524)
        }
        SendError::Transport(_) | SendError::IdleTimeout(_) => false,
        SendError::ReconnectsExhausted(cause) => is_permanent(cause),
        _ => true,
    }
}

/// How long to set a channel aside after this failure.
fn cooldown(error: &SendError, failures: u32) -> Duration {
    let Some((status, retry_after)) = status_of(error) else {
        return Duration::ZERO;
    };
    match status {
        401 | 403 => 10 * MINUTE,
        402 => 15 * MINUTE,
        429 => match retry_after {
            Some(wait) => wait.clamp(MINUTE, 10 * MINUTE),
            None => (MINUTE * (1 << failures.saturating_sub(1).min(5))).min(30 * MINUTE),
        },
        500 | 502 | 503 | 504 => MINUTE,
        _ => Duration::ZERO,
    }
}

/// The wait before the next attempt, or `None` to stop. A channel not tried
/// yet needs no wait.
fn retry_delay(
    attempt: usize,
    repeated: bool,
    verdict: Verdict,
    elapsed: Duration,
) -> Option<Duration> {
    if !repeated {
        return Some(Duration::ZERO);
    }
    if verdict.permanent {
        return None;
    }
    let remaining = RETRY_BUDGET.checked_sub(elapsed)?;
    let delay = match verdict.retry_after {
        Some(wait) => wait,
        None => Duration::from_secs(*RETRY_DELAYS.get(attempt.checked_sub(1)?)?),
    };
    (delay <= remaining).then_some(delay)
}

/// A failed call on `channel`, as reported to the caller.
fn route_error(
    channel: &ResolvedChannel,
    provider: &str,
    model: &str,
    error: SendError,
) -> RouteError {
    let replay = matches!(error, SendError::ReplayUnsafe { .. });
    if !replay
        && provider.eq_ignore_ascii_case("openai")
        && matches!(status_of(&error), Some((404, _)))
    {
        return RouteError::NotFound {
            model: model.to_string(),
            source: error.into(),
        };
    }
    RouteError::Send {
        channel_id: channel.id.trim().to_string(),
        source: error.into(),
    }
}

/// What the latest failure says about trying again.
#[derive(Clone, Copy)]
struct Verdict {
    permanent: bool,
    retry_after: Option<Duration>,
}

/// The channels in the order a routing policy would try them.
struct Ranking {
    channels: Vec<ResolvedChannel>,
    decision: Value,
    max_failovers: i64,
}

pub struct Router<P = send::Client> {
    provider: P,
    resolver: Arc<dyn Resolver>,
    /// Downloads images for models that cannot see them.
    http: reqwest::Client,
    state: Shared,
}

impl<P: Provider> Router<P> {
    pub fn new(provider: P, resolver: Arc<dyn Resolver>, http: reqwest::Client) -> Self {
        Self {
            provider,
            resolver,
            http,
            state: Shared::default(),
        }
    }

    /// Streams one model turn from whichever channel can serve it. Once
    /// anything has reached `sink`, a failure is final.
    ///
    /// `idle_timeout` of zero leaves it to the configuration.
    pub async fn stream(
        &self,
        request: &StreamRequest,
        idle_timeout: Duration,
        mut sink: impl FnMut(&ResolvedChannel, ModelEvent) + Send,
    ) -> Result<(), RouteError> {
        let model = request.model_id.as_str();
        let started = Instant::now();
        let mut request = request.clone();
        let mut idle_timeout = if idle_timeout.is_zero() {
            self.resolver.idle_timeout()
        } else {
            idle_timeout
        };
        let ranking = self.rank(&mut request)?;
        let mut selected = String::new();
        let mut attempts = 0;
        let result = self
            .attempts(
                &request,
                &mut idle_timeout,
                ranking.as_ref(),
                &mut |channel, event| sink(channel, event),
                &mut selected,
                &mut attempts,
            )
            .await;
        if let Some(ranking) = ranking {
            let mut decision = ranking.decision;
            decision["modelId"] = model.trim().into();
            decision["selectedChannelId"] = selected.into();
            decision["attemptCount"] = attempts.into();
            decision["result"] = if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }
            .into();
            decision["durationMs"] = u64::try_from(started.elapsed().as_millis())
                .unwrap_or(u64::MAX)
                .into();
            self.resolver.record_decision(decision);
        }
        result
    }

    fn rank(&self, request: &mut StreamRequest) -> Result<Option<Ranking>, RouteError> {
        let Some(policy) = self.resolver.routing_policy() else {
            return Ok(None);
        };
        let Ok(policy) = routing::normalize_policy(policy) else {
            return Ok(None);
        };
        if policy["enabled"] != true {
            return Ok(None);
        }
        let channels = self
            .resolver
            .channels(&request.model_id)
            .map_err(RouteError::Channels)?;
        let candidates: Vec<Value> = channels
            .iter()
            .enumerate()
            .filter(|(_, channel)| !channel.id.trim().is_empty())
            .map(|(order, channel)| {
                let id = channel.id.trim();
                let cooling = self.cooling(&channel.fingerprint());
                let mut candidate = self
                    .resolver
                    .candidate_metrics(id)
                    .unwrap_or_else(|| json!({ "available": true }));
                candidate["channelId"] = id.into();
                candidate["configOrder"] = order.into();
                candidate["cooldown"] = cooling.into();
                candidate
            })
            .collect();
        let seed = hex::encode(&Sha256::digest(request.model_call_id.trim())[..8]);
        let decision = routing::rank(
            policy.clone(),
            json!({
                "requestHash": seed,
                "modelId": request.model_id.trim(),
                "candidates": candidates,
            }),
        )
        .map_err(RouteError::Channels)?;
        let channels = decision["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|score| score["eligible"] == true)
            .filter_map(|score| {
                channels
                    .iter()
                    .find(|c| score["channelId"] == c.id.trim())
                    .cloned()
            })
            .collect();
        let effort = decision["effectiveThinkingEffort"]
            .as_str()
            .unwrap_or_default()
            .trim();
        if !effort.is_empty() {
            cap_effort(&mut request.thinking_effort, effort);
        }
        Ok(Some(Ranking {
            channels,
            max_failovers: policy["maxFailoverAttempts"].as_i64().unwrap_or(0),
            decision,
        }))
    }

    async fn attempts(
        &self,
        request: &StreamRequest,
        idle_timeout: &mut Duration,
        ranking: Option<&Ranking>,
        sink: &mut (dyn FnMut(&ResolvedChannel, ModelEvent) + Send),
        selected: &mut String,
        attempts: &mut usize,
    ) -> Result<(), RouteError> {
        let model = request.model_id.as_str();
        let no_channel = || RouteError::NoChannel(model.to_string());
        let started = Instant::now();
        let mut tried: HashSet<String> = HashSet::new();
        // The first failure is the one reported.
        let mut first: Option<RouteError> = None;
        let mut latest: Option<Verdict> = None;
        let mut previous: Option<ResolvedChannel> = None;
        let mut failovers = 0;
        let mut idle_retries = 0;
        let mut retrying_idle = false;
        for attempt in 0..MAX_ATTEMPTS {
            let channel = match (ranking, previous.as_ref()) {
                (Some(_), Some(previous)) if retrying_idle => previous.clone(),
                (Some(ranking), _) => {
                    let Some(channel) = ranking
                        .channels
                        .iter()
                        .find(|c| !tried.contains(&c.fingerprint()))
                    else {
                        break;
                    };
                    if previous
                        .as_ref()
                        .is_some_and(|p| p.fingerprint() != channel.fingerprint())
                    {
                        if failovers >= ranking.max_failovers {
                            break;
                        }
                        failovers += 1;
                    }
                    channel.clone()
                }
                (None, _) => self.select(request, &tried)?.ok_or_else(no_channel)?,
            };
            let key = channel.fingerprint();
            // An idle retry has already done its own waiting.
            if let Some(verdict) = latest
                && !retrying_idle
            {
                let repeated = tried.contains(&key);
                match retry_delay(attempt, repeated, verdict, started.elapsed()) {
                    Some(delay) => sleep(delay).await,
                    None => break,
                }
            }
            retrying_idle = false;
            previous = Some(channel.clone());
            *selected = channel.id.trim().to_string();
            *attempts += 1;

            let Some(slot) = acquire(&self.state, &key, channel.max_concurrency_per_key).await
            else {
                // Not the provider's failure: just try another channel.
                first.get_or_insert(RouteError::Busy);
                latest = Some(Verdict {
                    permanent: true,
                    retry_after: None,
                });
                tried.insert(key);
                continue;
            };
            let version = lock(&self.state).health.get(&key).map_or(0, |h| h.version);
            let mut emitted = false;
            let result = self
                .call(request, &channel, *idle_timeout, &mut |event| {
                    emitted = true;
                    sink(&channel, event);
                })
                .await;
            drop(slot);
            let Err(mut error) = result else {
                self.succeeded(request, &key, version);
                return Ok(());
            };
            let provider = channel.provider.trim();
            if emitted || matches!(error, SendError::Interrupted(_)) {
                if !matches!(error, SendError::Interrupted(_)) {
                    error = SendError::Interrupted(error.into());
                }
                return Err(route_error(&channel, provider, model, error));
            }
            // A local rejection is no fault of the channel's.
            if matches!(error, SendError::Budget(_)) {
                return Err(route_error(&channel, provider, model, error));
            }
            self.failed(request, &key, &error);
            // The provider may already have run a hosted tool.
            if let Some(tool) = send::hosted_tool(&request.tools) {
                if !matches!(error, SendError::ReplayUnsafe { .. }) {
                    error = SendError::ReplayUnsafe {
                        tool,
                        source: error.into(),
                    };
                }
                return Err(route_error(&channel, provider, model, error));
            }
            tried.insert(key);
            latest = Some(Verdict {
                permanent: is_permanent(&error),
                retry_after: status_of(&error).and_then(|(_, wait)| wait),
            });
            let idle = matches!(error, SendError::IdleTimeout(_));
            first.get_or_insert_with(|| route_error(&channel, provider, model, error));
            if idle {
                idle_retries += 1;
                if idle_retries > MAX_IDLE_RETRIES {
                    break;
                }
                if idle_timeout.is_zero() || *idle_timeout > IDLE_RETRY_TIMEOUT {
                    *idle_timeout = IDLE_RETRY_TIMEOUT;
                }
                retrying_idle = true;
                sleep(IDLE_RETRY_DELAY).await;
            }
        }
        Err(first.unwrap_or_else(no_channel))
    }

    async fn call(
        &self,
        request: &StreamRequest,
        channel: &ResolvedChannel,
        idle_timeout: Duration,
        sink: &mut (dyn FnMut(ModelEvent) + Send),
    ) -> Result<(), SendError> {
        let mut bound = bind(request, channel);
        bound.request.messages = messages::sanitize(&request.messages);
        let model = bound.request.provider_model_id.clone();
        messages::placeholder_images(&mut bound.request.messages, &model, &self.http).await;
        let timeouts = Timeouts::for_idle(idle_timeout);
        let mut emitted = false;
        let result = self
            .provider
            .stream(&bound, timeouts, &mut |event| {
                emitted = true;
                sink(event);
            })
            .await;
        match result {
            Err(SendError::Status {
                status: 404 | 405, ..
            }) if bound.upgraded && !emitted => {
                downgrade(&mut bound, channel);
                self.provider.stream(&bound, timeouts, sink).await
            }
            result => result,
        }
    }

    /// The channel that served this conversation before if it is still usable,
    /// else the first one not cooling down, else the one that recovers first.
    fn select(
        &self,
        request: &StreamRequest,
        tried: &HashSet<String>,
    ) -> Result<Option<ResolvedChannel>, RouteError> {
        let channels = self
            .resolver
            .channels(&request.model_id)
            .map_err(RouteError::Channels)?;
        let now = Instant::now();
        let mut state = lock(&self.state);
        state
            .health
            .retain(|_, h| h.cooldown_until > now || now - h.last_failure < FORGET_AFTER);
        let cooling = |state: &State, key: &str| {
            state
                .health
                .get(key)
                .map(|h| h.cooldown_until)
                .filter(|until| *until > now)
        };
        if let Some(key) = affinity_key(request)
            && let Some((sticky, used)) = state.affinity.get(&key)
            && now - *used <= AFFINITY_TTL
            && !tried.contains(sticky)
            && cooling(&state, sticky).is_none()
            && let Some(channel) = channels
                .iter()
                .find(|c| !c.id.trim().is_empty() && c.fingerprint() == *sticky)
        {
            return Ok(Some(channel.clone()));
        }
        let mut earliest: Option<(Instant, &ResolvedChannel)> = None;
        for channel in &channels {
            match cooling(&state, &channel.fingerprint()) {
                None => return Ok(Some(channel.clone())),
                Some(until) if earliest.is_none_or(|(best, _)| until < best) => {
                    earliest = Some((until, channel));
                }
                Some(_) => {}
            }
        }
        Ok(earliest.map(|(_, channel)| channel.clone()))
    }

    fn cooling(&self, key: &str) -> bool {
        lock(&self.state)
            .health
            .get(key)
            .is_some_and(|h| h.cooldown_until > Instant::now())
    }

    fn succeeded(&self, request: &StreamRequest, key: &str, version: u64) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        // A failure recorded while this call ran still stands.
        if state.health.get(key).is_some_and(|h| h.version <= version) {
            state.health.remove(key);
        }
        if let Some(conversation) = affinity_key(request) {
            state
                .affinity
                .retain(|_, (_, used)| now - *used <= AFFINITY_TTL);
            state.affinity.insert(conversation, (key.to_string(), now));
        }
    }

    fn failed(&self, request: &StreamRequest, key: &str, error: &SendError) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        if let Some(conversation) = affinity_key(request)
            && state
                .affinity
                .get(&conversation)
                .is_some_and(|(sticky, _)| sticky == key)
        {
            state.affinity.retain(|_, (sticky, _)| sticky != key);
        }
        let existing = state.health.get(key).copied();
        let failures = match existing {
            Some(health) if now - health.last_failure < FORGET_AFTER => health.failures + 1,
            _ => 1,
        };
        let wait = cooldown(error, failures);
        if wait.is_zero() {
            if let Some(health) = state.health.get_mut(key) {
                health.failures = failures;
                health.last_failure = now;
            }
            return;
        }
        state.version += 1;
        let version = state.version;
        let until = existing.map_or(now + wait, |h| h.cooldown_until.max(now + wait));
        state.health.insert(
            key.to_string(),
            Health {
                cooldown_until: until,
                version,
                failures,
                last_failure: now,
            },
        );
    }
}

fn affinity_key(request: &StreamRequest) -> Option<(String, String)> {
    let conversation = request.conversation_id.trim();
    (!conversation.is_empty()).then(|| {
        (
            conversation.to_string(),
            request.model_id.trim().to_string(),
        )
    })
}

/// Holds a turn's effort to the policy's maximum.
fn cap_effort(effort: &mut String, maximum: &str) {
    use cursor_core::modelcontext;
    let current = modelcontext::normalize_standard_thinking_effort(effort);
    // A custom effort the user picked outranks the policy.
    if current.is_empty()
        && !modelcontext::normalize_custom_thinking_effort(effort.clone())
            .unwrap_or_default()
            .is_empty()
    {
        return;
    }
    let maximum = modelcontext::normalize_standard_thinking_effort(maximum);
    *effort = if maximum == "disabled" || current.is_empty() {
        maximum.to_string()
    } else if maximum.is_empty() {
        current.to_string()
    } else {
        modelcontext::cap_thinking_effort(current, maximum).to_string()
    };
}
