//! How the client reaches a server: `Laravel\Mcp\Client\Transport` and `Contracts\Transport`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use laravel::http::client::{self, Error as HttpError};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::error::{self, ClientError};
use super::oauth::WwwAuthenticateChallenge;
use crate::enums::{ProtocolHandshake, ProtocolVersion, RequestHeader};

/// A bearer token, fixed or read on every request: `string|Closure`.
#[derive(Clone)]
pub enum Token {
    /// A fixed token.
    Fixed(String),
    /// A token read when a request is sent.
    Resolve(Arc<dyn Fn() -> String + Send + Sync>),
}

impl Token {
    fn value(&self) -> String {
        match self {
            Self::Fixed(token) => token.clone(),
            Self::Resolve(resolve) => resolve(),
        }
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

impl From<&str> for Token {
    fn from(token: &str) -> Self {
        Self::Fixed(token.to_owned())
    }
}

impl From<String> for Token {
    fn from(token: String) -> Self {
        Self::Fixed(token)
    }
}

/// A channel to an MCP server: `Laravel\Mcp\Client\Contracts\Transport`, and `UsesProtocol`.
pub trait Transport: Send + Sync {
    /// Opens the channel.
    fn connect(&mut self) -> BoxFuture<'_, laravel::Result<()>>;

    /// Closes the channel.
    fn disconnect(&mut self) -> BoxFuture<'_, ()>;

    /// Sends a message, with headers for the transports that have them.
    fn send(&mut self, message: String, headers: Vec<(String, String)>) -> BoxFuture<'_, laravel::Result<()>>;

    /// The next message from the server.
    fn receive(&mut self) -> BoxFuture<'_, laravel::Result<String>>;

    /// How long to wait for the server.
    fn set_timeout_seconds(&mut self, seconds: f64);

    /// What it takes to rebuild the transport: `recipe()`.
    fn recipe(&self) -> Map<String, Value>;

    /// The protocol version the next messages use: `UsesProtocol::useProtocol()`.
    fn use_protocol(&mut self, protocol_version: ProtocolVersion) {
        let _ = protocol_version;
    }

    /// The HTTP transport, for web clients.
    #[doc(hidden)]
    fn as_http(&mut self) -> Option<&mut HttpTransport> {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Stdio
// ---------------------------------------------------------------------------------------------

/// A server run as a subprocess, speaking newline-delimited JSON: `StdioTransport`.
pub struct StdioTransport {
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    timeout_seconds: f64,
    process: Option<(Child, ChildStdin, BufReader<ChildStdout>)>,
}

impl StdioTransport {
    /// Runs `command` with `args` and `env`.
    pub fn new(command: impl Into<String>, args: Vec<String>, env: Vec<(String, String)>) -> Self {
        Self {
            command: command.into(),
            args,
            env,
            timeout_seconds: 30.0,
            process: None,
        }
    }

    fn running(&mut self) -> bool {
        self.process
            .as_mut()
            .is_some_and(|(child, _, _)| matches!(child.try_wait(), Ok(None)))
    }

    async fn fail_with(&mut self, message: String) -> laravel::Error {
        self.stop().await;
        error::client(message)
    }

    async fn stop(&mut self) {
        if let Some((mut child, stdin, _)) = self.process.take() {
            drop(stdin);
            if matches!(child.try_wait(), Ok(None)) {
                let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
                let _ = child.kill().await;
            }
        }
    }
}

impl Transport for StdioTransport {
    fn connect(&mut self) -> BoxFuture<'_, laravel::Result<()>> {
        Box::pin(async move {
            if self.running() {
                return Ok(());
            }
            let mut command = Command::new(&self.command);
            command
                .args(&self.args)
                .envs(self.env.iter().cloned())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            let mut child = command.spawn().map_err(|_| {
                error::client(format!(
                    "Failed to start process [{}]. Make sure the command exists.",
                    self.command
                ))
            })?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| error::client("Transport is not connected."))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| error::client("Transport is not connected."))?;
            self.process = Some((child, stdin, BufReader::new(stdout)));
            Ok(())
        })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(self.stop())
    }

    fn send(&mut self, message: String, _headers: Vec<(String, String)>) -> BoxFuture<'_, laravel::Result<()>> {
        Box::pin(async move {
            if !self.running() {
                return Err(error::client("Transport is not connected."));
            }
            let (_, stdin, _) = self
                .process
                .as_mut()
                .ok_or_else(|| error::client("Transport is not connected."))?;
            stdin.write_all(format!("{message}\n").as_bytes()).await?;
            stdin.flush().await?;
            Ok(())
        })
    }

    fn receive(&mut self) -> BoxFuture<'_, laravel::Result<String>> {
        Box::pin(async move {
            let timeout = Duration::from_secs_f64(self.timeout_seconds.max(0.0));
            let Some((_, _, stdout)) = self.process.as_mut() else {
                return Err(error::client("Transport is not connected."));
            };
            let mut line = String::new();
            match tokio::time::timeout(timeout, stdout.read_line(&mut line)).await {
                Err(_) => {
                    self.stop().await;
                    Err(ClientError::Timeout("Timed out while waiting for server response.".into()).into())
                }
                Ok(Ok(_)) if line.ends_with('\n') => Ok(line),
                Ok(_) => {
                    let mut stderr = String::new();
                    if let Some((child, _, _)) = self.process.as_mut()
                        && let Some(mut pipe) = child.stderr.take()
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(100),
                            tokio::io::AsyncReadExt::read_to_string(&mut pipe, &mut stderr),
                        )
                        .await;
                    }
                    let stderr = stderr.trim();
                    let suffix = if stderr.is_empty() {
                        String::new()
                    } else {
                        format!(" stderr: {stderr}")
                    };
                    let message = format!(
                        "Subprocess [{}] closed its output before sending a complete response.{suffix}",
                        self.command
                    );
                    Err(self.fail_with(message).await)
                }
            }
        })
    }

    fn set_timeout_seconds(&mut self, seconds: f64) {
        self.timeout_seconds = seconds;
    }

    fn recipe(&self) -> Map<String, Value> {
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect();
        let Value::Object(recipe) = json!({
            "driver": "stdio",
            "command": self.command,
            "args": self.args,
            "env": env,
            "timeoutSeconds": self.timeout_seconds,
        }) else {
            unreachable!()
        };
        recipe
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------

/// A server behind a URL, over streamable HTTP: `HttpTransport`.
pub struct HttpTransport {
    url: String,
    token: Option<Token>,
    protocol_version: Option<ProtocolVersion>,
    session_id: Option<String>,
    initialized: bool,
    timeout_seconds: f64,
    custom_headers: Vec<(String, String)>,
    queue: VecDeque<String>,
}

impl HttpTransport {
    /// A transport to `url`.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            token: None,
            protocol_version: None,
            session_id: None,
            initialized: false,
            timeout_seconds: 30.0,
            custom_headers: Vec::new(),
            queue: VecDeque::new(),
        }
    }

    /// Sends a bearer token: `withToken($token)`.
    pub fn with_token(&mut self, token: Token) {
        self.token = Some(token);
    }

    /// Adds headers to every request: `withHeaders($headers)`.
    pub fn with_headers(&mut self, headers: impl IntoIterator<Item = (String, String)>) {
        for (name, value) in headers {
            if let Some(existing) = self.custom_headers.iter_mut().find(|(existing, _)| *existing == name) {
                existing.1 = value;
            } else {
                self.custom_headers.push((name, value));
            }
        }
    }

    /// The headers added to every request: `customHeaders()`.
    #[must_use]
    pub fn custom_headers(&self) -> &[(String, String)] {
        &self.custom_headers
    }

    /// The URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    fn reset(&mut self) {
        self.protocol_version = None;
        self.session_id = None;
        self.initialized = false;
        self.queue.clear();
    }

    fn fail_with(&mut self, message: String) -> laravel::Error {
        self.reset();
        error::client(message)
    }

    fn headers(&self, mirrored: Vec<(String, String)>) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = vec![("Accept".into(), "application/json, text/event-stream".into())];
        headers.extend(self.era_headers());
        for (name, value) in mirrored {
            headers.retain(|(existing, _)| *existing != name);
            headers.push((name, value));
        }
        if let Some(token) = self.token.as_ref().map(Token::value).filter(|token| !token.is_empty()) {
            headers.retain(|(existing, _)| existing != "Authorization");
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        }
        for (name, value) in &self.custom_headers {
            if name.to_lowercase().starts_with("mcp-") {
                continue;
            }
            headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            headers.push((name.clone(), value.clone()));
        }
        headers
    }

    fn era_headers(&self) -> Vec<(String, String)> {
        let version = self.protocol_version;
        if let Some(version) = version.filter(|version| version.handshake() == ProtocolHandshake::Discovery) {
            return vec![(RequestHeader::ProtocolVersion.value().into(), version.value().into())];
        }
        let mut headers = Vec::new();
        if let Some(session) = &self.session_id {
            headers.push(("MCP-Session-Id".into(), session.clone()));
        }
        if self.initialized
            && let Some(version) = version
        {
            headers.push((RequestHeader::ProtocolVersion.value().into(), version.value().into()));
        }
        headers
    }

    fn request(&self, method: &str, headers: Vec<(String, String)>) -> client::PendingRequest {
        let request = match method {
            "DELETE" => client::delete(&self.url),
            _ => client::post(&self.url),
        };
        request
            .headers(self.headers(headers))
            .timeout(Duration::from_secs_f64(self.timeout_seconds.max(0.0)))
            .configure_transport(|transport| transport.redirect(client::reqwest::redirect::Policy::none()))
    }

    fn has_json_rpc_error(content: &str) -> bool {
        serde_json::from_str::<Value>(content).ok().is_some_and(|body| {
            body.get("jsonrpc") == Some(&json!("2.0")) && body.get("error").is_some_and(Value::is_object)
        })
    }

    fn queue_sse_event(&mut self, data: &str) -> laravel::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if let Ok(Value::Object(decoded)) = serde_json::from_str::<Value>(data)
            && decoded.get("method").is_some_and(|method| !method.is_null())
            && decoded.get("id").is_some_and(|id| !id.is_null())
        {
            return Err(self.fail_with(
                "The server initiated a request over the SSE stream, which this HTTP client does not support.".into(),
            ));
        }
        self.queue.push_back(data.to_owned());
        Ok(())
    }

    async fn terminate_session(&mut self) {
        if self.session_id.is_none() {
            return;
        }
        let _ = self.request("DELETE", Vec::new()).send().await;
    }
}

impl Transport for HttpTransport {
    fn connect(&mut self) -> BoxFuture<'_, laravel::Result<()>> {
        self.reset();
        Box::pin(async { Ok(()) })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.terminate_session().await;
            self.reset();
        })
    }

    fn send(&mut self, message: String, headers: Vec<(String, String)>) -> BoxFuture<'_, laravel::Result<()>> {
        Box::pin(async move {
            let had_session = self.session_id.is_some();
            let response = match self
                .request("POST", headers)
                .body(message, "application/json")
                .stream()
                .await
            {
                Ok(response) => response,
                Err(HttpError::Connection(connection)) => {
                    let url = self.url.clone();
                    return Err(self.fail_with(format!("HTTP request to [{url}] failed: {connection}")));
                }
                Err(other) => return Err(other.into()),
            };
            let status = response.status().as_u16();
            if response.redirect() {
                self.reset();
                return Err(ClientError::Transport(format!(
                    "The endpoint [{}] responded with a redirect [{status}], which is not followed.",
                    self.url
                ))
                .into());
            }
            if self
                .protocol_version
                .is_some_and(|version| version.handshake() == ProtocolHandshake::Initialize)
                && let Some(session) = response.header("MCP-Session-Id").filter(|session| !session.is_empty())
            {
                self.session_id = Some(session.to_owned());
            }
            if status == 401 || status == 403 {
                let challenge = WwwAuthenticateChallenge::parse(response.header("WWW-Authenticate"));
                self.reset();
                return Err(ClientError::AuthorizationRequired {
                    message: format!(
                        "The server responded with HTTP {status} for endpoint [{}]. Authorization is required.",
                        self.url
                    ),
                    challenge: Some(challenge),
                }
                .into());
            }
            if status == 404 && had_session {
                self.reset();
                return Err(ClientError::SessionExpired(format!(
                    "Session expired. The server responded with HTTP 404 for endpoint [{}].",
                    self.url
                ))
                .into());
            }
            if !response.successful() {
                let content = response.into_response().await?.text().trim().to_owned();
                if Self::has_json_rpc_error(&content) {
                    self.queue.push_back(content);
                    return Ok(());
                }
                let url = self.url.clone();
                if status == 404 || (status >= 500 && status != 501) {
                    return Err(self.fail_with(format!("Unexpected HTTP status [{status}] from endpoint [{url}].")));
                }
                self.reset();
                return Err(ClientError::Transport(format!(
                    "The endpoint [{url}] rejected the request with HTTP status [{status}]."
                ))
                .into());
            }
            if self
                .protocol_version
                .is_some_and(|version| version.handshake() == ProtocolHandshake::Initialize)
            {
                self.initialized = true;
            }
            if response
                .header("Content-Type")
                .unwrap_or_default()
                .contains("text/event-stream")
            {
                let mut chunks = response.chunks();
                let mut buffer: Vec<u8> = Vec::new();
                while let Some(chunk) = chunks.next().await {
                    buffer.extend_from_slice(&chunk?);
                    while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                        let line: Vec<u8> = buffer.drain(..=position).collect();
                        let line = String::from_utf8_lossy(&line).trim().to_owned();
                        if let Some(data) = line.strip_prefix("data:") {
                            self.queue_sse_event(data.trim())?;
                        }
                    }
                }
                let line = String::from_utf8_lossy(&buffer).trim().to_owned();
                if let Some(data) = line.strip_prefix("data:") {
                    self.queue_sse_event(data.trim())?;
                }
                return Ok(());
            }
            let content = response.into_response().await?.text().trim().to_owned();
            if status == 202 || content.is_empty() {
                return Ok(());
            }
            self.queue.push_back(content);
            Ok(())
        })
    }

    fn receive(&mut self) -> BoxFuture<'_, laravel::Result<String>> {
        let message = self.queue.pop_front();
        Box::pin(async move { message.ok_or_else(|| error::client("No message available from the HTTP transport.")) })
    }

    fn set_timeout_seconds(&mut self, seconds: f64) {
        self.timeout_seconds = seconds;
    }

    fn recipe(&self) -> Map<String, Value> {
        let headers: Map<String, Value> = self
            .custom_headers
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        let Value::Object(recipe) = json!({
            "driver": "http",
            "url": self.url,
            "token": self.token.as_ref().map(Token::value),
            "headers": headers,
            "timeoutSeconds": self.timeout_seconds,
        }) else {
            unreachable!()
        };
        recipe
    }

    fn use_protocol(&mut self, protocol_version: ProtocolVersion) {
        if let Some(previous) = self.protocol_version
            && previous.handshake() != protocol_version.handshake()
        {
            self.session_id = None;
            self.initialized = false;
        }
        self.protocol_version = Some(protocol_version);
    }

    fn as_http(&mut self) -> Option<&mut HttpTransport> {
        Some(self)
    }
}

/// Rebuilds a transport from its [`recipe`](Transport::recipe): `TransportFactory::fromRecipe()`.
///
/// # Errors
///
/// Fails for an unknown or malformed recipe.
pub fn from_recipe(recipe: &Map<String, Value>) -> laravel::Result<Box<dyn Transport>> {
    let timeout = recipe.get("timeoutSeconds").and_then(Value::as_f64);
    let mut transport: Box<dyn Transport> = match recipe.get("driver").and_then(Value::as_str) {
        Some("stdio") => {
            let (Some(Value::String(command)), args, env) = (
                recipe.get("command"),
                recipe.get("args").cloned().unwrap_or(json!([])),
                recipe.get("env").cloned().unwrap_or(json!({})),
            ) else {
                return Err(error::client("Invalid stdio transport recipe."));
            };
            let args = match args {
                Value::Array(args) => args
                    .into_iter()
                    .map(|arg| arg.as_str().map(str::to_owned).unwrap_or_else(|| arg.to_string()))
                    .collect(),
                _ => return Err(error::client("Invalid stdio transport recipe.")),
            };
            let env = match env {
                Value::Object(env) => env
                    .into_iter()
                    .map(|(key, value)| {
                        (
                            key,
                            value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
                        )
                    })
                    .collect(),
                Value::Array(items) if items.is_empty() => Vec::new(),
                _ => return Err(error::client("Invalid stdio transport recipe.")),
            };
            Box::new(StdioTransport::new(command.clone(), args, env))
        }
        Some("http") => {
            let Some(Value::String(url)) = recipe.get("url") else {
                return Err(error::client("Invalid http transport recipe."));
            };
            let mut transport = HttpTransport::new(url.clone());
            if let Some(Value::String(token)) = recipe.get("token") {
                transport.with_token(Token::Fixed(token.clone()));
            }
            if let Some(Value::Object(headers)) = recipe.get("headers") {
                transport.with_headers(headers.iter().map(|(name, value)| {
                    (
                        name.clone(),
                        value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
                    )
                }));
            }
            Box::new(transport)
        }
        _ => return Err(error::client("Unable to rebuild transport from an unknown recipe.")),
    };
    if let Some(timeout) = timeout {
        transport.set_timeout_seconds(timeout);
    }
    Ok(transport)
}
