//! The JSON-RPC exchange and version negotiation with a server: `Laravel\Mcp\Client\Protocol`.

use serde_json::{Map, Value, json};

use super::cache::ResponseCache;
use super::error::{self, ClientError};
use super::methods::{Method, Simple};
use super::schema::{DiscoverResult, InitializeResult};
use super::transport::Transport;
use crate::enums::{ErrorCode, MetaKey, ProtocolHandshake, ProtocolVersion};
use crate::json_rpc::{JsonRpcException, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use crate::schema::Implementation;

type Object = Map<String, Value>;

/// The handshake's outcome: `NegotiatedConnection`.
#[derive(Debug, Clone)]
pub(crate) struct NegotiatedConnection {
    pub protocol_version: ProtocolVersion,
    pub result: Negotiated,
}

#[derive(Debug, Clone)]
pub(crate) enum Negotiated {
    Discover(DiscoverResult),
    Initialize(InitializeResult),
}

impl NegotiatedConnection {
    fn capabilities(&self) -> &Object {
        match &self.result {
            Negotiated::Discover(result) => &result.capabilities,
            Negotiated::Initialize(result) => &result.capabilities,
        }
    }

    fn server_info(&self) -> Option<&Implementation> {
        match &self.result {
            Negotiated::Discover(result) => result.server_info.as_ref(),
            Negotiated::Initialize(result) => Some(&result.server_info),
        }
    }

    fn instructions(&self) -> Option<&str> {
        match &self.result {
            Negotiated::Discover(result) => result.instructions.as_deref(),
            Negotiated::Initialize(result) => result.instructions.as_deref(),
        }
    }
}

fn json_rpc(error: &laravel::Error) -> Option<&JsonRpcException> {
    error.downcast_ref::<JsonRpcException>()
}

/// The client's side of the protocol: `Protocol`.
pub(crate) struct Protocol {
    pub(crate) transport: Box<dyn Transport>,
    client_info: Implementation,
    pinned: Option<ProtocolVersion>,
    connected: bool,
    connecting: bool,
    next_request_id: i64,
    connection: Option<NegotiatedConnection>,
    cache: Option<ResponseCache>,
}

impl Protocol {
    pub(crate) fn new(
        transport: Box<dyn Transport>,
        client_info: Implementation,
        pinned: Option<ProtocolVersion>,
    ) -> Self {
        Self {
            transport,
            client_info,
            pinned,
            connected: false,
            connecting: false,
            next_request_id: 1,
            connection: None,
            cache: None,
        }
    }

    pub(crate) const fn connected(&self) -> bool {
        self.connected
    }

    pub(crate) fn initialize_result(&self) -> Option<InitializeResult> {
        match self.connection.as_ref().map(|connection| &connection.result) {
            Some(Negotiated::Initialize(result)) => Some(result.clone()),
            _ => None,
        }
    }

    pub(crate) fn discover_result(&self) -> Option<DiscoverResult> {
        match self.connection.as_ref().map(|connection| &connection.result) {
            Some(Negotiated::Discover(result)) => Some(result.clone()),
            _ => None,
        }
    }

    pub(crate) fn capabilities(&self) -> Object {
        self.connection
            .as_ref()
            .map(|connection| connection.capabilities().clone())
            .unwrap_or_default()
    }

    pub(crate) fn server_info(&self) -> Option<Implementation> {
        self.connection
            .as_ref()
            .and_then(|connection| connection.server_info().cloned())
    }

    pub(crate) fn instructions(&self) -> Option<String> {
        self.connection
            .as_ref()
            .and_then(|connection| connection.instructions().map(str::to_owned))
    }

    pub(crate) async fn pin_protocol_version(&mut self, protocol_version: Option<ProtocolVersion>) {
        self.pinned = protocol_version;
        self.connection = None;
        if self.connected {
            self.disconnect().await;
        }
    }

    pub(crate) const fn pinned_protocol_version(&self) -> Option<ProtocolVersion> {
        self.pinned
    }

    pub(crate) fn use_cache(&mut self, cache: Option<ResponseCache>) {
        self.cache = cache;
    }

    pub(crate) const fn cache(&self) -> Option<&ResponseCache> {
        self.cache.as_ref()
    }

    pub(crate) async fn connect(&mut self) -> laravel::Result<()> {
        if self.connected {
            return Ok(());
        }
        self.transport.connect().await?;
        self.connecting = true;
        let handshake = self.handshake().await;
        self.connecting = false;
        if let Err(error) = handshake {
            self.disconnect().await;
            return Err(error);
        }
        self.connected = true;
        Ok(())
    }

    async fn handshake(&mut self) -> laravel::Result<()> {
        if let Some(pinned) = self.pinned {
            let connection = if pinned.handshake() == ProtocolHandshake::Discovery {
                self.discover(Some(pinned)).await?
            } else {
                self.initialize(pinned, true).await?
            };
            self.connection = Some(connection);
            return Ok(());
        }
        let remembered = self.connection.as_ref().map(|connection| connection.protocol_version);
        if let Some(remembered) = remembered.filter(|version| version.handshake() == ProtocolHandshake::Initialize) {
            match self.initialize(remembered, false).await {
                Ok(connection) => {
                    self.connection = Some(connection);
                    return Ok(());
                }
                Err(error) if error::of(&error).is_some_and(ClientError::is_oauth) => return Err(error),
                Err(_) => {
                    self.connection = None;
                    self.transport.connect().await?;
                }
            }
        }
        self.connection = Some(self.probe().await?);
        Ok(())
    }

    async fn probe(&mut self) -> laravel::Result<NegotiatedConnection> {
        let rejection = match self.discover(None).await {
            Ok(connection) => return Ok(connection),
            Err(error) => {
                if let Some(exception) = json_rpc(&error) {
                    if identifies_modern_server(exception) {
                        let exception = exception.clone();
                        return self.retry_with_mutual_version(exception, error).await;
                    }
                    if !identifies_legacy_server(exception) {
                        return Err(error);
                    }
                    None
                } else if error::of(&error).is_some_and(ClientError::is_transport) {
                    Some(error)
                } else {
                    return Err(error);
                }
            }
        };
        let legacy = async {
            self.transport.connect().await?;
            self.initialize(ProtocolVersion::V2025_11_25, false).await
        }
        .await;
        match legacy {
            Ok(connection) => Ok(connection),
            Err(error) if error::of(&error).is_some_and(ClientError::is_oauth) => Err(error),
            Err(error) => match rejection {
                Some(rejection) => Err(error::client(format!(
                    "{} The legacy handshake also failed: {error}",
                    rejection
                ))),
                None => Err(error),
            },
        }
    }

    async fn initialize(
        &mut self,
        protocol_version: ProtocolVersion,
        pinned: bool,
    ) -> laravel::Result<NegotiatedConnection> {
        let mut params = Map::new();
        params.insert("protocolVersion".into(), json!(protocol_version.value()));
        params.insert("capabilities".into(), json!({}));
        params.insert("clientInfo".into(), self.client_info.to_value());
        let result = self
            .attempt(
                &Simple {
                    method: "initialize",
                    params,
                },
                protocol_version,
            )
            .await?;
        let result = InitializeResult::from(&result)?;
        let settled = ProtocolVersion::try_from_str(&result.protocol_version)
            .ok_or_else(|| error::client("Invalid initialize response from server."))?;
        if pinned && settled != protocol_version {
            return Err(version_mismatch(settled, protocol_version));
        }
        self.notify("notifications/initialized", Some(settled)).await?;
        Ok(NegotiatedConnection {
            protocol_version: settled,
            result: Negotiated::Initialize(result),
        })
    }

    async fn discover(&mut self, pinned: Option<ProtocolVersion>) -> laravel::Result<NegotiatedConnection> {
        let offered = pinned.unwrap_or(ProtocolVersion::LATEST);
        let result = self
            .attempt(
                &Simple {
                    method: "server/discover",
                    params: Map::new(),
                },
                offered,
            )
            .await?;
        let result = DiscoverResult::from(&result)?;
        let versions: Vec<&str> = result.supported_versions.iter().map(String::as_str).collect();
        let Some(settled) = ProtocolVersion::preferred_from(&versions) else {
            return Err(error::client(format!(
                "The server supports protocol versions [{}]. This client supports [{}].",
                result.supported_versions.join(", "),
                ProtocolVersion::client_supported().join(", "),
            )));
        };
        if let Some(pinned) = pinned
            && settled != pinned
        {
            return Err(version_mismatch(settled, pinned));
        }
        if settled.handshake() == ProtocolHandshake::Initialize {
            return Box::pin(self.initialize(settled, false)).await;
        }
        Ok(NegotiatedConnection {
            protocol_version: settled,
            result: Negotiated::Discover(result),
        })
    }

    async fn retry_with_mutual_version(
        &mut self,
        exception: JsonRpcException,
        error: laravel::Error,
    ) -> laravel::Result<NegotiatedConnection> {
        let supported: Option<Vec<String>> = exception
            .data()
            .and_then(|data| data.get("supported"))
            .and_then(Value::as_array)
            .map(|versions| versions.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        let version = supported.and_then(|versions| {
            let versions: Vec<&str> = versions.iter().map(String::as_str).collect();
            ProtocolVersion::preferred_from(&versions)
        });
        match version.filter(|version| version.handshake() == ProtocolHandshake::Initialize) {
            Some(version) => self.initialize(version, false).await,
            None => Err(error),
        }
    }

    pub(crate) async fn disconnect(&mut self) {
        self.connected = false;
        self.transport.disconnect().await;
    }

    /// Sends a method and returns its result, from the cache when it holds one: `dispatch()`.
    pub(crate) async fn dispatch(&mut self, method: &dyn Method) -> laravel::Result<Object> {
        let Some(cache) = self.cache.clone() else {
            return self.round_trip(method).await;
        };
        let recipe = self.transport.recipe();
        let key = cache.lookup(method, &recipe).await?;
        if let Some((_, Some(cached))) = &key {
            return Ok(cached.clone());
        }
        let result = self.round_trip(method).await?;
        if let Some((keys, None)) = key {
            cache.store(&keys, &result).await?;
        }
        Ok(result)
    }

    async fn round_trip(&mut self, method: &dyn Method) -> laravel::Result<Object> {
        if !self.connected && !self.connecting {
            self.connect().await?;
        }
        let version = self.connection_protocol()?;
        match self.attempt(method, version).await {
            Err(error) if matches!(error::of(&error), Some(ClientError::SessionExpired(_))) => {
                self.connect().await?;
                let version = self.connection_protocol()?;
                self.attempt(method, version).await
            }
            result => result,
        }
    }

    async fn attempt(&mut self, method: &dyn Method, protocol_version: ProtocolVersion) -> laravel::Result<Object> {
        self.transport.use_protocol(protocol_version);
        let id = self.next_request_id;
        self.next_request_id += 1;
        let request = JsonRpcRequest::new(id, method.method(), self.params(method, protocol_version));
        let response = match self.exchange(method, &request, protocol_version, id).await {
            Ok(response) => response,
            Err(error) => {
                if self.connected {
                    self.disconnect().await;
                }
                return Err(error);
            }
        };
        if let Some(Value::Object(error)) = response.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Unknown JSON-RPC error.");
            let code = error
                .get("code")
                .and_then(Value::as_i64)
                .filter(|_| error.get("code").is_some_and(Value::is_i64))
                .unwrap_or(0);
            let mut exception = JsonRpcException::new(message, code, response.get("id").cloned());
            if let Some(data) = error.get("data").filter(|data| data.is_object() || data.is_array()) {
                exception = exception.with_data(data.clone());
            }
            return Err(exception.into());
        }
        Ok(response
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default())
    }

    async fn exchange(
        &mut self,
        method: &dyn Method,
        request: &JsonRpcRequest,
        protocol_version: ProtocolVersion,
        id: i64,
    ) -> laravel::Result<Object> {
        let headers = self.request_headers(method, request, protocol_version)?;
        self.transport.send(request.to_json(), headers).await?;
        let response = loop {
            let raw = self.transport.receive().await?;
            let response: Value = serde_json::from_str(&raw)
                .map_err(|error| error::client(format!("Malformed JSON-RPC response from server: {error}")))?;
            let Value::Object(response) = response else {
                return Err(error::client("Invalid JSON-RPC response from server."));
            };
            if response.get("jsonrpc") != Some(&json!("2.0")) {
                return Err(error::client("Invalid JSON-RPC response from server."));
            }
            self.handle_server_request(&response).await?;
            let response_id = response.get("id");
            let matches = response_id == Some(&json!(id));
            let orphan_error = response_id.is_none_or(Value::is_null) && response.contains_key("error");
            if matches || orphan_error {
                break response;
            }
        };
        let has_result = response.contains_key("result");
        let has_error = response.contains_key("error");
        if has_result == has_error {
            return Err(error::client(
                "Invalid JSON-RPC response: must contain exactly one of \"result\" or \"error\".",
            ));
        }
        if has_error
            && !response
                .get("error")
                .is_some_and(|error| error.is_object() || error.is_array())
        {
            return Err(error::client("Invalid JSON-RPC error payload."));
        }
        Ok(response)
    }

    fn request_headers(
        &self,
        method: &dyn Method,
        request: &JsonRpcRequest,
        protocol_version: ProtocolVersion,
    ) -> laravel::Result<Vec<(String, String)>> {
        if protocol_version.handshake() != ProtocolHandshake::Discovery {
            return Ok(Vec::new());
        }
        let mut headers = request.mirrored_headers();
        for (name, value) in method.request_headers()? {
            headers.retain(|(existing, _)| *existing != name);
            headers.push((name, value));
        }
        Ok(headers)
    }

    fn params(&self, method: &dyn Method, protocol_version: ProtocolVersion) -> Object {
        let mut params = method.params();
        if protocol_version.handshake() != ProtocolHandshake::Discovery {
            return params;
        }
        let mut meta = Map::new();
        meta.insert(MetaKey::ProtocolVersion.value().into(), json!(protocol_version.value()));
        meta.insert(MetaKey::ClientCapabilities.value().into(), json!({}));
        meta.insert(MetaKey::ClientInfo.value().into(), self.client_info.to_value());
        match params.remove("_meta") {
            Some(Value::Object(given)) => meta.extend(given),
            Some(Value::Null) | None => {}
            Some(other) => {
                meta.insert("0".into(), other);
            }
        }
        params.insert("_meta".into(), Value::Object(meta));
        params
    }

    pub(crate) async fn notify(
        &mut self,
        method: &str,
        protocol_version: Option<ProtocolVersion>,
    ) -> laravel::Result<()> {
        let version = match protocol_version {
            Some(version) => version,
            None => self.connection_protocol()?,
        };
        self.transport.use_protocol(version);
        let notification = JsonRpcNotification::new(method, Map::new());
        self.transport.send(notification.to_json(), Vec::new()).await
    }

    pub(crate) fn connection_protocol(&self) -> laravel::Result<ProtocolVersion> {
        self.connection
            .as_ref()
            .map(|connection| connection.protocol_version)
            .ok_or_else(|| error::client("The client has not negotiated a protocol version."))
    }

    async fn handle_server_request(&mut self, frame: &Object) -> laravel::Result<()> {
        let (Some(Value::String(method)), Some(id)) = (frame.get("method"), frame.get("id")) else {
            return Ok(());
        };
        if !(id.is_i64() || id.is_u64() || id.is_string()) {
            return Ok(());
        }
        let response = if method == "ping" {
            JsonRpcResponse::result(id.clone(), Map::new())
        } else {
            JsonRpcResponse::error(
                Some(id.clone()),
                -32601,
                format!("Method [{method}] not supported by this client."),
                None,
            )
        };
        self.transport.send(response.to_json(), Vec::new()).await
    }
}

fn version_mismatch(settled: ProtocolVersion, pinned: ProtocolVersion) -> laravel::Error {
    error::client(format!(
        "The server settled on protocol version [{}] while [{}] was requested.",
        settled.value(),
        pinned.value()
    ))
}

fn identifies_modern_server(exception: &JsonRpcException) -> bool {
    [
        ErrorCode::HeaderMismatch,
        ErrorCode::MissingRequiredClientCapability,
        ErrorCode::UnsupportedProtocolVersion,
    ]
    .iter()
    .any(|code| *code as i64 == exception.code())
}

fn identifies_legacy_server(exception: &JsonRpcException) -> bool {
    let code = exception.code();
    [
        ErrorCode::ParseError,
        ErrorCode::InvalidRequest,
        ErrorCode::MethodNotFound,
    ]
    .iter()
    .any(|known| *known as i64 == code)
        || (-32099..=-32000).contains(&code)
}
