use axum::{body::Body, extract::Request, response::Response};
use cursor_backend::connect::{
    self, COMPRESSED, Code, ConnectError, Decoder, END_STREAM, MessageStream, encode, gzip,
};
use cursor_proto::aiserver::v1::{AvailableModelsRequest, AvailableModelsResponse};
use futures_util::{StreamExt, stream};
use http_body_util::BodyExt;
use prost::Message;
use serde_json::{Value, json};

const LIMIT: usize = 1024;

fn names(list: &[&str]) -> AvailableModelsRequest {
    AvailableModelsRequest {
        additional_model_names: list.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn reply(request: AvailableModelsRequest) -> AvailableModelsResponse {
    AvailableModelsResponse {
        model_names: request.additional_model_names,
        ..Default::default()
    }
}

fn request(content_type: &str, body: Vec<u8>) -> Request {
    Request::post("/x")
        .header("content-type", content_type)
        .body(body.into())
        .unwrap()
}

async fn unary(request: Request) -> Response {
    connect::unary(request, LIMIT, |_, message: AvailableModelsRequest| async {
        if message.additional_model_names == ["fail"] {
            return Err(ConnectError::new(Code::NotFound, "nope"));
        }
        Ok(reply(message))
    })
    .await
}

async fn body_of(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

fn envelopes(data: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut decoder = Decoder::default();
    decoder.push(data);
    std::iter::from_fn(|| decoder.next(usize::MAX).unwrap())
        .map(|(flags, payload)| (flags, payload.to_vec()))
        .collect()
}

#[tokio::test]
async fn unary_speaks_protobuf_and_json() {
    let response = unary(request("application/proto", names(&["a"]).encode_to_vec())).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "application/proto");
    let decoded = AvailableModelsResponse::decode(body_of(response).await.as_slice()).unwrap();
    assert_eq!(decoded.model_names, ["a"]);

    let response = unary(request(
        "application/json; charset=utf-8",
        br#"{"additionalModelNames":["b"]}"#.to_vec(),
    ))
    .await;
    let decoded: Value = serde_json::from_slice(&body_of(response).await).unwrap();
    assert_eq!(decoded, json!({"modelNames": ["b"]}));
}

#[tokio::test]
async fn unary_reports_errors_as_json_with_the_mapped_status() {
    let cases = [
        (
            request("application/proto", names(&["fail"]).encode_to_vec()),
            404,
            "not_found",
        ),
        (
            request("application/proto", vec![0xff; 4]),
            400,
            "invalid_argument",
        ),
        (
            request("application/proto", vec![0; LIMIT + 1]),
            429,
            "resource_exhausted",
        ),
    ];
    for (input, status, code) in cases {
        let response = unary(input).await;
        assert_eq!(response.status(), status, "{code}");
        let body: Value = serde_json::from_slice(&body_of(response).await).unwrap();
        assert_eq!(body["code"], code);
    }
    let response = unary(request("application/grpc", Vec::new())).await;
    assert_eq!(response.status(), 415);
}

#[tokio::test]
async fn gzip_bodies_are_bounded_after_decompression() {
    let mut input = request("application/proto", gzip(&names(&["z"]).encode_to_vec()));
    input
        .headers_mut()
        .insert("content-encoding", "gzip".parse().unwrap());
    assert_eq!(unary(input).await.status(), 200);

    let mut bomb = request("application/proto", gzip(&vec![0; 100_000]));
    bomb.headers_mut()
        .insert("content-encoding", "gzip".parse().unwrap());
    assert_eq!(unary(bomb).await.status(), 429);
}

async fn bidi(chunks: Vec<Vec<u8>>, gzipped: bool) -> Vec<(u8, Vec<u8>)> {
    let body = Body::from_stream(stream::iter(
        chunks.into_iter().map(Ok::<_, std::io::Error>),
    ));
    let mut builder = Request::post("/x").header("content-type", "application/connect+proto");
    if gzipped {
        builder = builder.header("connect-content-encoding", "gzip");
    }
    let response = connect::bidi(builder.body(body).unwrap(), LIMIT, |_, incoming| {
        let replies: MessageStream<AvailableModelsResponse> =
            Box::pin(incoming.map(|item: Result<AvailableModelsRequest, _>| item.map(reply)));
        Ok(replies)
    })
    .await;
    assert_eq!(response.status(), 200);
    envelopes(&body_of(response).await)
}

#[tokio::test]
async fn streams_reassemble_messages_split_across_chunks() {
    let mut wire = encode(0, &names(&["a"]).encode_to_vec()).to_vec();
    wire.extend(encode(COMPRESSED, &gzip(&names(&["b"]).encode_to_vec())));
    let chunks = wire.chunks(3).map(<[u8]>::to_vec).collect();

    let out = bidi(chunks, true).await;

    let replies: Vec<_> = out[..2]
        .iter()
        .map(|(_, d)| {
            AvailableModelsResponse::decode(d.as_slice())
                .unwrap()
                .model_names
        })
        .collect();
    assert_eq!(replies, [["a"], ["b"]]);
    assert_eq!(out[2], (END_STREAM, b"{}".to_vec()));
    assert_eq!(out.len(), 3);
}

#[tokio::test]
async fn a_truncated_stream_ends_with_an_error() {
    let wire = encode(0, &names(&["a"]).encode_to_vec());

    let out = bidi(vec![wire[..wire.len() - 1].to_vec()], false).await;

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, END_STREAM);
    let end: Value = serde_json::from_slice(&out[0].1).unwrap();
    assert_eq!(end["error"]["code"], "invalid_argument");
}

#[tokio::test]
async fn server_streams_take_one_message() {
    let body = encode(0, &names(&["n"]).encode_to_vec()).to_vec();
    let input = request("application/connect+proto", body);

    let response =
        connect::server_stream(input, LIMIT, |_, message: AvailableModelsRequest| async {
            let items = vec![Ok(reply(message.clone())), Ok(reply(message))];
            let replies: MessageStream<AvailableModelsResponse> = Box::pin(stream::iter(items));
            Ok(replies)
        })
        .await;

    let out = envelopes(&body_of(response).await);
    assert_eq!(out.len(), 3);
    assert_eq!(out[2].0, END_STREAM);
}
