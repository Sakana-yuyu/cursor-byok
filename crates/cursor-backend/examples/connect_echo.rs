//! A tiny server for checking interoperability with other Connect clients.
//! Prints its address, then serves until killed.

use axum::{Router, extract::Request, routing::any};
use cursor_backend::connect::{self, Code, ConnectError, DEFAULT_READ_LIMIT, ErrorDetail};
use cursor_proto::aiserver::v1::{AvailableModelsRequest, AvailableModelsResponse};
use futures_util::StreamExt;

fn echo(request: &AvailableModelsRequest) -> Result<AvailableModelsResponse, ConnectError> {
    if request.additional_model_names == ["fail"] {
        let detail = ErrorDetail::new(&AvailableModelsRequest::default());
        return Err(ConnectError::new(Code::ResourceExhausted, "boom").with_detail(detail));
    }
    Ok(AvailableModelsResponse {
        model_names: request.additional_model_names.clone(),
        ..Default::default()
    })
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let app = Router::new()
        .route(
            "/test.Echo/Unary",
            any(|request: Request| {
                connect::unary(request, DEFAULT_READ_LIMIT, |_, message| async move {
                    echo(&message)
                })
            }),
        )
        .route(
            "/test.Echo/Bidi",
            any(|request: Request| {
                connect::bidi(request, DEFAULT_READ_LIMIT, |_, incoming| {
                    Ok(Box::pin(incoming.map(|item| echo(&item?))))
                })
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{}", listener.local_addr()?);
    axum::serve(listener, app).await
}
