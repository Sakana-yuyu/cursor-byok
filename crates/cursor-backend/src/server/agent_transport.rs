//! 三种 Agent 传输共享同一请求的事件队列，消息封装和订阅期限各自独立。
use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use cursor_proto::agent::v1::{
    AgentClientMessage, AgentServerMessage, BidiPollRequest, BidiPollResponse, BidiRequestId,
    agent_client_message::Message as Input,
};
use futures_util::{StreamExt, stream};
use prost::Message;

use super::AppState;
use crate::{
    broker::{Broker, Event, Subscription},
    connect::{self, Code, ConnectError, MessageStream},
    service::heartbeat_server_message,
};

pub(super) fn is_grok_build(headers: &HeaderMap) -> bool {
    headers
        .get("x-cursor-client-app")
        .filter(|v| !v.is_empty())
        .or_else(|| headers.get("x-cursor-client-type"))
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"glass"))
}

struct Listener {
    broker: Broker,
    id: String,
    sub: Subscription,
    pending: VecDeque<Event>,
    done: bool,
    polling: bool,
    incoming: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(task) = self.incoming.take() {
            task.abort();
        }
        if self.polling {
            self.broker.with(&self.id, |s| s.polling = false);
        }
        if self.broker.unsubscribe(&self.id, &self.sub.id) == 0 {
            self.broker.remove_if_idle(&self.id);
        }
    }
}

fn invalid(message: impl ToString) -> ConnectError {
    ConnectError::new(Code::InvalidArgument, message.to_string())
}

fn terminal(event: &Event) -> Result<(), ConnectError> {
    if event.error_code.is_empty() && event.error_message.is_empty() {
        return Ok(());
    }
    let code = match event.error_code.as_str() {
        "canceled" => Code::Canceled,
        "invalid_argument" => Code::InvalidArgument,
        "resource_exhausted" => Code::ResourceExhausted,
        "unavailable" => Code::Unavailable,
        "deadline_exceeded" => Code::DeadlineExceeded,
        _ => Code::Internal,
    };
    Err(ConnectError::new(code, &event.error_message))
}

impl Listener {
    fn open(state: &AppState, headers: &HeaderMap, id: &str) -> Result<Self, ConnectError> {
        let id = id.trim();
        if id.is_empty() {
            return Err(invalid("缺少 request_id"));
        }
        let sub = state.service.subscribe_stream(id).map_err(invalid)?;
        state.service.record_parent_link_headers(id, headers);
        Ok(Self {
            broker: state.service.broker().clone(),
            id: id.to_string(),
            sub,
            pending: VecDeque::new(),
            done: false,
            polling: false,
            incoming: None,
        })
    }

    fn read(&self) -> Result<Vec<Event>, ConnectError> {
        self.broker
            .read(&self.id, self.sub.cursor)
            .map_err(|e| ConnectError::new(Code::Unavailable, e.to_string()))
    }

    async fn fill(&mut self, wait: Duration) -> Result<(), ConnectError> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            self.pending.extend(self.read()?);
            if !self.pending.is_empty() {
                return Ok(());
            }
            match tokio::time::timeout_at(deadline, self.sub.signal.recv()).await {
                Ok(Some(())) => continue,
                Ok(None) => self.done = true,
                Err(_) => {}
            }
            return Ok(());
        }
    }

    fn messages(self) -> MessageStream<AgentServerMessage> {
        Box::pin(stream::try_unfold(self, |mut listener| async move {
            while !listener.done {
                if listener.pending.is_empty() {
                    listener.fill(Duration::from_secs(15)).await?;
                }
                let Some(event) = listener.pending.pop_front() else {
                    if listener.done {
                        return Ok(None);
                    }
                    return Ok(Some((heartbeat_server_message(), listener)));
                };
                listener.sub.cursor += 1;
                if event.end {
                    terminal(&event)?;
                    if listener.pending.is_empty() {
                        listener.fill(Duration::from_millis(500)).await?;
                    }
                    listener.done = listener.pending.is_empty();
                }
                if let Some(message) = event.message {
                    return Ok(Some((message, listener)));
                }
            }
            Ok(None)
        }))
    }

    async fn poll(mut self, start: bool) -> Result<MessageStream<BidiPollResponse>, ConnectError> {
        let initial = self.sub.cursor;
        let (cursor, mut seq) = self
            .broker
            .with(&self.id, |state| {
                if state.polling {
                    return None;
                }
                state.polling = true;
                let (cursor, seq) = state.poll_position;
                Some(if start {
                    (initial, 0)
                } else {
                    (cursor.max(initial), seq)
                })
            })
            .flatten()
            .ok_or_else(|| ConnectError::new(Code::AlreadyExists, "同一请求已有轮询在进行"))?;
        self.polling = true;
        self.sub.cursor = cursor;
        self.fill(Duration::from_secs(2)).await?;
        let end = cursor + self.pending.len();
        if self.pending.is_empty() && seq > 0 {
            self.pending.push_back(Event {
                message: Some(heartbeat_server_message()),
                ..Default::default()
            });
        }
        let mut replies = Vec::new();
        while let Some(event) = self.pending.pop_front() {
            if self.sub.cursor < end {
                self.sub.cursor += 1;
            }
            if let Some(msg) = &event.message {
                replies.push(Ok(BidiPollResponse {
                    seqno: seq,
                    data: hex::encode(msg.encode_to_vec()),
                    eof: None,
                }));
                seq += 1;
            }
            if event.end {
                terminal(&event)?;
                if self.pending.is_empty() {
                    self.fill(Duration::from_millis(500)).await?;
                    if !self.pending.is_empty() {
                        break;
                    }
                }
                if self.pending.is_empty() {
                    replies.push(Ok(BidiPollResponse {
                        seqno: seq,
                        eof: Some(true),
                        ..Default::default()
                    }));
                }
            }
        }
        self.broker
            .with(&self.id, |s| s.poll_position = (self.sub.cursor, seq));
        Ok(Box::pin(stream::iter(replies)))
    }
}

pub(super) async fn run_sse(State(state): State<Arc<AppState>>, req: Request) -> Response {
    connect::server_stream(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |headers, payload: BidiRequestId| async move {
            Ok(Listener::open(&state, &headers, &payload.request_id)?.messages())
        },
    )
    .await
}

pub(super) async fn run_poll(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let mut response = connect::server_stream(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |headers, payload: BidiPollRequest| async move {
            let id = payload
                .request_id
                .ok_or_else(|| invalid("缺少 request_id"))?;
            Listener::open(&state, &headers, &id.request_id)?
                .poll(payload.start_request.unwrap_or(false))
                .await
        },
    )
    .await;
    response.headers_mut().insert(
        "x-cursor-agent-transport-mode",
        HeaderValue::from_static("http1_poll"),
    );
    response
}

pub(super) async fn run(State(state): State<Arc<AppState>>, req: Request) -> Response {
    connect::bidi(
        req,
        connect::DEFAULT_READ_LIMIT,
        move |headers, mut incoming: MessageStream<AgentClientMessage>| {
            let id = headers
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("run-{:032x}", rand::random::<u128>()));
            let mut listener = Listener::open(&state, &headers, &id)?;
            let grok = is_grok_build(&headers);
            listener.incoming = Some(tokio::spawn(async move {
                let mut first = true;
                while let Some(item) = incoming.next().await {
                    let Ok(msg) = item else {
                        let _ =
                            state
                                .service
                                .broker()
                                .fail(&id, "invalid_argument", "无法解析消息");
                        return;
                    };
                    if first
                        && !matches!(
                            msg.message,
                            Some(Input::RunRequest(_) | Input::PrewarmRequest(_))
                        )
                    {
                        break;
                    }
                    first = false;
                    if let Err(err) = state
                        .service
                        .handle_client_message_from(&id, msg, grok)
                        .await
                    {
                        let _ = state.service.broker().fail(&id, "invalid_argument", &err);
                        return;
                    }
                }
                if first {
                    let _ = state.service.broker().fail(
                        &id,
                        "invalid_argument",
                        "首条消息必须是运行或预热请求",
                    );
                }
            }));
            Ok(listener.messages())
        },
    )
    .await
}
