//! Bridges `stream_driver::ProviderLauncher` to the model router & HTTP sender.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::config::ConfigManager;
use crate::model::budget::BudgetError;
use crate::model::channel::ResolvedChannel;
use crate::model::router::{Resolver, RouteError, Router};
use crate::model::send;
use crate::model::types::ModelEvent;
use crate::pass::{OPENAI_RESPONSES_SOURCE, ThinkingDone};
use crate::provider_event::{ProviderEvent, ToolInvocation};
use crate::stream_driver::{ProviderLauncher, ProviderStart};
use crate::turn::Usage;

/// Resolves model channels from a live `ConfigManager`.
pub struct ConfigChannelResolver {
    configs: Arc<ConfigManager>,
}

impl ConfigChannelResolver {
    pub fn new(configs: Arc<ConfigManager>) -> Self {
        Self { configs }
    }
}

impl Resolver for ConfigChannelResolver {
    fn channels(&self, model_id: &str) -> Result<Vec<ResolvedChannel>, String> {
        Ok(self.configs.resolve_channels(model_id))
    }

    fn idle_timeout(&self) -> Duration {
        let secs = self.configs.current().provider_stream_idle_timeout;
        if secs > 0 {
            Duration::from_secs(secs as u64)
        } else {
            Duration::ZERO
        }
    }

    fn routing_policy(&self) -> Option<serde_json::Value> {
        let policy = self.configs.current().routing.policy;
        if !policy.enabled {
            return None;
        }
        serde_json::to_value(policy).ok()
    }

    fn candidate_metrics(&self, channel_id: &str) -> Option<serde_json::Value> {
        self.configs.candidate_metrics(channel_id)
    }

    fn record_decision(&self, decision: serde_json::Value) {
        self.configs.record_routing_decision(decision);
    }
}

/// Converts a provider `ModelEvent` into the stream actor's `ProviderEvent`.
pub fn model_event_to_provider_event(event: ModelEvent) -> ProviderEvent {
    match event {
        ModelEvent::TextDelta(text) => ProviderEvent::TextDelta(text),
        ModelEvent::ThinkingDelta(text) => ProviderEvent::ThinkingDelta { text, style: 0 },
        ModelEvent::ThinkingCompleted {
            duration_ms,
            signature,
            opaque,
            item,
        } => {
            let signature_source = if item.is_some() {
                OPENAI_RESPONSES_SOURCE.to_string()
            } else if !signature.is_empty() {
                "anthropic".to_string()
            } else {
                String::new()
            };
            let (item_id, status, summary) = match item {
                Some(it) => (
                    it.id,
                    it.status,
                    serde_json::to_vec(&it.summary).unwrap_or_default(),
                ),
                None => (String::new(), String::new(), Vec::new()),
            };
            ProviderEvent::ThinkingCompleted {
                done: ThinkingDone {
                    duration_ms,
                    signature,
                    signature_source,
                    opaque,
                    item_id,
                    status,
                    summary,
                },
                style: 0,
            }
        }
        ModelEvent::ToolCall {
            call_id,
            provider_call_id,
            name,
            arguments,
            item_id,
            item_status,
        } => ProviderEvent::ToolInvocation(ToolInvocation {
            call_id,
            tool_name: name,
            args_json: arguments,
            provider_item_id: item_id,
            provider_call_id,
            provider_status: item_status,
        }),
        ModelEvent::TurnFinished {
            finish_reason,
            usage,
        } => ProviderEvent::TurnFinished {
            finish_reason,
            usage: Usage {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                usage_present: usage.present,
                cache_read_present: usage.cache_read_present,
                cache_write_present: usage.cache_write_present,
            },
        },
    }
}

/// Production `ProviderLauncher` backed by `model::router::Router` and `model::send::Client`.
pub struct RouterProviderLauncher {
    router: Arc<Router<send::Client>>,
}

impl RouterProviderLauncher {
    pub fn new(configs: Arc<ConfigManager>) -> Result<Self, String> {
        let proxy_resolver = Arc::new(cursor_platform::netproxy::Resolver::default());
        let client = send::Client::new(Arc::clone(&proxy_resolver)).map_err(|e| e.to_string())?;
        let http = reqwest::Client::builder()
            .proxy(reqwest::Proxy::custom(move |url| {
                proxy_resolver.proxy_for(url)
            }))
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        let resolver: Arc<dyn Resolver> = Arc::new(ConfigChannelResolver::new(configs));
        Ok(Self {
            router: Arc::new(Router::new(client, resolver, http)),
        })
    }

    /// Runs a single non-agent completion (used by CommitMessage, skill summary, etc.).
    pub async fn stream_oneshot(
        &self,
        request: &crate::model::types::StreamRequest,
    ) -> Result<String, String> {
        let mut text = String::new();
        self.router
            .stream(request, Duration::ZERO, |_channel, event| {
                if let ModelEvent::TextDelta(chunk) = event {
                    text.push_str(&chunk);
                }
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(text)
    }
}

impl ProviderLauncher for RouterProviderLauncher {
    fn start(&self, start: ProviderStart) {
        let router = Arc::clone(&self.router);
        tokio::spawn(async move {
            let (tx, mut rx) = mpsc::unbounded_channel::<ProviderEvent>();
            let emitter = start.clone();
            let forward_task = tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    if emitter.emit(event).await.is_err() {
                        break;
                    }
                }
            });

            let started = std::time::Instant::now();
            let result = router
                .stream(
                    &start.stream_request,
                    Duration::ZERO,
                    |channel, model_event| {
                        start.note_channel(channel, started);
                        let _ = tx.send(model_event_to_provider_event(model_event));
                    },
                )
                .await;

            if let Err(error) = &result {
                // 只有本地有类型的超限错误会走这个分支，不能根据上游正文判断是否已发出请求。
                let event = match error {
                    RouteError::Send { source, .. }
                        if matches!(
                            source.as_ref(),
                            send::SendError::Budget(BudgetError::Exceeded { .. })
                        ) =>
                    {
                        ProviderEvent::ContextWindowExceeded
                    }
                    _ => ProviderEvent::ProviderError(None),
                };
                let _ = tx.send(event);
            }
            drop(tx);
            let _ = forward_task.await;
            if result.is_ok() {
                let _ = start.done(false).await;
            }
        });
    }
}
