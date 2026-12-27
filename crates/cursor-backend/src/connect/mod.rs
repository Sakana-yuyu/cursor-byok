//! The server side of the Connect protocol, for protobuf and JSON codecs.
//!
//! Only Connect is implemented; the gRPC and gRPC-Web protocols the Go handlers
//! also accepted are answered with `415`.

mod envelope;
mod error;

use std::{future::Future, pin::Pin, time::Duration};

use axum::{body::Body, extract::Request, response::Response};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt, stream};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use prost::{Message, Name};
use serde_json::json;

pub use envelope::{COMPRESSED, Decoder, END_STREAM, encode, gunzip, gzip};
pub use error::{Code, ConnectError, ErrorDetail};

/// The default bound for one request message.
pub const DEFAULT_READ_LIMIT: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Proto,
    Json,
}

/// A message both codecs can carry.
pub trait Wire: Message + Name + Default + Send + 'static {}
impl<M: Message + Name + Default + Send + 'static> Wire for M {}

impl Codec {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "proto" => Some(Self::Proto),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn decode<M: Wire>(self, data: &[u8]) -> Result<M, ConnectError> {
        let invalid =
            |e: String| ConnectError::new(Code::InvalidArgument, format!("unmarshal: {e}"));
        match self {
            Self::Proto => M::decode(data).map_err(|e| invalid(e.to_string())),
            Self::Json => {
                let value = serde_json::from_slice(data).map_err(|e| invalid(e.to_string()))?;
                cursor_proto::from_json(value).map_err(|e| invalid(e.to_string()))
            }
        }
    }

    pub fn encode<M: Wire>(self, message: &M) -> Result<Vec<u8>, ConnectError> {
        match self {
            Self::Proto => Ok(message.encode_to_vec()),
            Self::Json => cursor_proto::to_json(message)
                .and_then(|v| serde_json::to_vec(&v).map_err(cursor_proto::JsonError::Json))
                .map_err(|e| ConnectError::new(Code::Internal, format!("marshal: {e}"))),
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim()
}

/// The codec named by `application/{prefix}{codec}`.
fn codec_of(headers: &HeaderMap, prefix: &str) -> Option<Codec> {
    let value = header_str(headers, "content-type").to_ascii_lowercase();
    let essence = value.split(';').next().unwrap_or_default().trim();
    Codec::from_name(essence.strip_prefix("application/")?.strip_prefix(prefix)?)
}

fn timeout_of(headers: &HeaderMap) -> Option<Duration> {
    header_str(headers, "connect-timeout-ms")
        .parse()
        .ok()
        .map(Duration::from_millis)
}

fn unsupported() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
    response.headers_mut().insert(
        http::HeaderName::from_static("accept-post"),
        HeaderValue::from_static(
            "application/proto, application/json, \
             application/connect+proto, application/connect+json",
        ),
    );
    response
}

fn method_not_allowed() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

fn respond(status: StatusCode, content_type: &str, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

/// A failed unary call: the error as JSON whatever the request's codec.
pub fn unary_error(error: &ConnectError) -> Response {
    respond(
        error.code.http_status(),
        "application/json",
        Body::from(error.to_json().to_string()),
    )
}

async fn read_all(body: Body, limit: usize) -> Result<Bytes, ConnectError> {
    let mut chunks = body.into_data_stream();
    let mut out = BytesMut::new();
    while let Some(chunk) = chunks.next().await {
        let chunk =
            chunk.map_err(|e| ConnectError::new(Code::Unknown, format!("read request: {e}")))?;
        if out.len() + chunk.len() > limit {
            return Err(envelope::too_large(limit));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

/// Serves one request/response call.
pub async fn unary<Req, Res, F, Fut>(request: Request, limit: usize, handler: F) -> Response
where
    Req: Wire,
    Res: Wire,
    F: FnOnce(HeaderMap, Req) -> Fut,
    Fut: Future<Output = Result<Res, ConnectError>>,
{
    if request.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(codec) = codec_of(request.headers(), "") else {
        return unsupported();
    };
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let timeout = timeout_of(&headers);

    let call = async {
        let mut data = read_all(body, limit).await?;
        match header_str(&headers, "content-encoding") {
            "" | "identity" => {}
            "gzip" => data = gunzip(&data, limit)?.into(),
            other => return Err(unknown_encoding(other)),
        }
        let message = codec.decode::<Req>(&data)?;
        let reply = handler(headers.clone(), message).await?;
        codec.encode(&reply)
    };
    let result = match timeout {
        Some(timeout) => tokio::time::timeout(timeout, call)
            .await
            .unwrap_or_else(|_| Err(deadline())),
        None => call.await,
    };
    match result {
        Ok(data) => {
            let content_type = match codec {
                Codec::Proto => "application/proto",
                Codec::Json => "application/json",
            };
            respond(StatusCode::OK, content_type, Body::from(data))
        }
        Err(error) => unary_error(&error),
    }
}

fn unknown_encoding(name: &str) -> ConnectError {
    ConnectError::new(Code::Unimplemented, format!("unknown compression {name:?}"))
}

fn deadline() -> ConnectError {
    ConnectError::new(Code::DeadlineExceeded, "deadline exceeded")
}

pub type MessageStream<M> = Pin<Box<dyn Stream<Item = Result<M, ConnectError>> + Send>>;

/// The request messages of a streaming call, decoded as they arrive.
fn requests<Req: Wire>(
    body: Body,
    codec: Codec,
    gzipped: bool,
    limit: usize,
) -> MessageStream<Req> {
    struct State {
        chunks: axum::body::BodyDataStream,
        decoder: Decoder,
        failed: bool,
    }
    let state = State {
        chunks: body.into_data_stream(),
        decoder: Decoder::default(),
        failed: false,
    };
    Box::pin(stream::unfold(state, move |mut state| async move {
        if state.failed {
            return None;
        }
        let item = loop {
            match state.decoder.next(limit) {
                Err(error) => break Err(error),
                Ok(Some((flags, _))) if flags & END_STREAM != 0 => return None,
                Ok(Some((flags, data))) => {
                    break if flags & COMPRESSED == 0 {
                        codec.decode::<Req>(&data)
                    } else if gzipped {
                        gunzip(&data, limit).and_then(|d| codec.decode::<Req>(&d))
                    } else {
                        Err(ConnectError::new(
                            Code::Internal,
                            "compressed message without a negotiated encoding",
                        ))
                    };
                }
                Ok(None) => match state.chunks.next().await {
                    Some(Ok(chunk)) => state.decoder.push(&chunk),
                    Some(Err(e)) => {
                        break Err(ConnectError::new(Code::Canceled, format!("read: {e}")));
                    }
                    None if state.decoder.is_mid_message() => {
                        break Err(ConnectError::new(
                            Code::InvalidArgument,
                            "request ended inside a message",
                        ));
                    }
                    None => return None,
                },
            }
        };
        state.failed = item.is_err();
        Some((item, state))
    }))
}

fn end_of_stream(error: Option<&ConnectError>) -> Bytes {
    let body = match error {
        Some(error) => json!({"error": error.to_json()}),
        None => json!({}),
    };
    encode(END_STREAM, body.to_string().as_bytes())
}

/// Frames reply messages and closes the stream with its outcome.
fn replies<Res: Wire>(
    codec: Codec,
    messages: MessageStream<Res>,
    timeout: Option<Duration>,
) -> Body {
    let deadline_at = timeout.map(|t| tokio::time::Instant::now() + t);
    let frames = stream::unfold(Some(messages), move |messages| async move {
        let mut messages = messages?;
        let next = match deadline_at {
            Some(at) => tokio::time::timeout_at(at, messages.next())
                .await
                .unwrap_or_else(|_| Some(Err(deadline()))),
            None => messages.next().await,
        };
        let item = next.map(|result| result.and_then(|m| codec.encode(&m)));
        Some(match item {
            Some(Ok(data)) => (encode(0, &data), Some(messages)),
            Some(Err(error)) => (end_of_stream(Some(&error)), None),
            None => (end_of_stream(None), None),
        })
    });
    Body::from_stream(frames.map(Ok::<_, std::convert::Infallible>))
}

/// Serves a bidirectional stream. The handler gets the incoming messages as they
/// arrive and returns the outgoing ones, so both directions run at once.
pub async fn bidi<Req, Res, F>(request: Request, limit: usize, handler: F) -> Response
where
    Req: Wire,
    Res: Wire,
    F: FnOnce(HeaderMap, MessageStream<Req>) -> Result<MessageStream<Res>, ConnectError>,
{
    if request.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(codec) = codec_of(request.headers(), "connect+") else {
        return unsupported();
    };
    let (parts, body) = request.into_parts();
    let timeout = timeout_of(&parts.headers);
    let outcome = match header_str(&parts.headers, "connect-content-encoding") {
        "" | "identity" => Ok(false),
        "gzip" => Ok(true),
        other => Err(unknown_encoding(other)),
    }
    .and_then(|gzipped| {
        let incoming = requests::<Req>(body, codec, gzipped, limit);
        handler(parts.headers.clone(), incoming)
    });
    let content_type = match codec {
        Codec::Proto => "application/connect+proto",
        Codec::Json => "application/connect+json",
    };
    let body = match outcome {
        Ok(messages) => replies(codec, messages, timeout),
        Err(error) => Body::from(end_of_stream(Some(&error))),
    };
    respond(StatusCode::OK, content_type, body)
}

/// Serves a call with one request message and a stream of replies.
pub async fn server_stream<Req, Res, F, Fut>(request: Request, limit: usize, handler: F) -> Response
where
    Req: Wire,
    Res: Wire,
    F: FnOnce(HeaderMap, Req) -> Fut + Send + 'static,
    Fut: Future<Output = Result<MessageStream<Res>, ConnectError>> + Send + 'static,
{
    bidi::<Req, Res, _>(request, limit, move |headers, mut incoming| {
        let replies = stream::once(async move {
            let message = incoming.next().await.unwrap_or_else(|| {
                Err(ConnectError::new(
                    Code::Unimplemented,
                    "request has no message",
                ))
            })?;
            handler(headers, message).await
        });
        Ok(Box::pin(replies.flat_map(|outcome| match outcome {
            Ok(stream) => stream,
            Err(error) => Box::pin(stream::iter([Err(error)])),
        })))
    })
    .await
}
