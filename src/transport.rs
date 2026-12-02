//! Transports: the streamable HTTP transport of web servers, and the stdio transport of local
//! servers.

use std::sync::Arc;

use laravel::http::{IntoResponse, Response, StatusCode, Streamed};
use laravel::stream::StreamExt;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::enums::ErrorCode;
use crate::request::Identity;
use crate::server::{Origin, Outcome, RunningServer, Server};

/// The largest request body the HTTP transport reads.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// Answer an HTTP request to a web server: a JSON response for one message, `202 Accepted` for
/// a notification, or server-sent events for a streamed answer.
///
/// # Errors
///
/// In debug mode, an error the server didn't turn into a JSON-RPC error.
pub async fn serve(server: Arc<dyn Server>, request: laravel::axum::extract::Request) -> laravel::Result<Response> {
    let request = laravel::http::Request::from_http(request);
    let server_url = request.url();
    let (parts, body) = request.into_http().into_parts();
    let bytes = laravel::axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|error| laravel::abort_with(StatusCode::PAYLOAD_TOO_LARGE, error.to_string()))?;
    let raw = String::from_utf8_lossy(&bytes).into_owned();

    let headers = parts.headers.clone();
    let origin = Origin {
        headers: Some(headers),
        server_url: Some(server_url),
        identity: Identity::Http(Arc::new(parts)),
    };

    let running = RunningServer::start(server.as_ref());
    let outcome = running.handle(&raw, &origin).await?;

    Ok(match outcome {
        Outcome::Nothing => json_response(StatusCode::ACCEPTED, String::new()),
        Outcome::Message(message) => {
            let status = status_code(&message);
            json_response(status, message)
        }
        Outcome::Stream(mut messages) => Streamed::channel(async move |sender| {
            while let Some(message) = messages.next().await {
                sender.send(format!("data: {message}\n\n")).await?;
            }
            Ok(())
        })
        .content_type("text/event-stream")
        .with_header("X-Accel-Buffering", "no")
        .into_response(),
    })
}

fn json_response(status: StatusCode, body: String) -> Response {
    body.into_response()
        .with_status(status)
        .with_header("content-type", "application/json")
}

/// The status of a reply: `404` for an unknown method, `500` for an internal error, `400` for
/// any other error, and `200` for a result.
fn status_code(message: &str) -> StatusCode {
    let Ok(Value::Object(reply)) = serde_json::from_str::<Value>(message) else {
        return StatusCode::OK;
    };
    let Some(Value::Object(error)) = reply.get("error") else {
        return StatusCode::OK;
    };

    match error.get("code").and_then(Value::as_i64) {
        Some(code) if code == ErrorCode::MethodNotFound.value() => StatusCode::NOT_FOUND,
        Some(code) if code == ErrorCode::InternalError.value() => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

/// Run a local server on stdin and stdout until stdin closes: each line is a message, and each
/// answer is a line.
///
/// # Errors
///
/// Fails when stdout can't be written, or, in debug mode, when the server fails to answer.
pub async fn run_stdio(server: Arc<dyn Server>) -> laravel::Result<()> {
    let running = RunningServer::start(server.as_ref());
    let origin = Origin::local();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        for message in running.handle(&line, &origin).await?.messages().await {
            stdout.write_all(message.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}
