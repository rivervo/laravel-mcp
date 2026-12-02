//! JSON-RPC 2.0 messages: requests, notifications, responses, and the errors a server answers
//! with.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::enums::{MetaKey, RequestHeader};
use crate::request::Request;

/// A JSON object.
pub type Object = Map<String, Value>;

/// Whether a value is a JSON object, or an empty array, which PHP can't tell apart from one.
pub(crate) fn is_object(value: &Value) -> bool {
    match value {
        Value::Object(_) => true,
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// The value as an object, treating an empty array as an empty object.
pub(crate) fn as_object(value: &Value) -> Option<Object> {
    match value {
        Value::Object(object) => Some(object.clone()),
        Value::Array(items) if items.is_empty() => Some(Map::new()),
        _ => None,
    }
}

/// Whether a value may be a request ID: a string or an integer.
pub(crate) fn is_id(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

/// An error a server answers a request with, as a JSON-RPC error response.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcException {
    message: String,
    code: i64,
    request_id: Option<Box<Value>>,
    data: Option<Box<Value>>,
}

impl JsonRpcException {
    /// An error with a message and a code, for the request with the given ID.
    pub fn new(message: impl Into<String>, code: impl Into<i64>, request_id: Option<Value>) -> Self {
        Self {
            message: message.into(),
            code: code.into(),
            request_id: request_id.map(Box::new),
            data: None,
        }
    }

    /// Attach data to the error.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(Box::new(data));
        self
    }

    /// The error's message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The error's code.
    #[must_use]
    pub const fn code(&self) -> i64 {
        self.code
    }

    /// The error's data.
    #[must_use]
    pub fn data(&self) -> Option<&Value> {
        self.data.as_deref()
    }

    /// The error as a JSON-RPC error response. The response leaves the ID out unless it's a
    /// string or an integer.
    #[must_use]
    pub fn to_json_rpc_response(&self) -> JsonRpcResponse {
        let id = self.request_id.as_deref().filter(|id| is_id(id)).cloned();

        JsonRpcResponse::error(id, self.code, &self.message, self.data.as_deref().cloned())
    }
}

impl fmt::Display for JsonRpcException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsonRpcException {}

/// A request: a message with an ID that expects a response.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcRequest {
    /// The request's ID, a string or an integer.
    pub id: Value,
    /// The method, such as `tools/call`.
    pub method: String,
    /// The parameters.
    pub params: Object,
}

impl JsonRpcRequest {
    /// A request with an ID, a method, and parameters.
    pub fn new(id: impl Into<Value>, method: impl Into<String>, params: Object) -> Self {
        Self {
            id: id.into(),
            method: method.into(),
            params,
        }
    }

    /// Parse a decoded JSON object that has an `id` member.
    ///
    /// # Errors
    ///
    /// Fails when the ID isn't a string or an integer, the `jsonrpc` member isn't `2.0`, the method
    /// is missing, or the parameters aren't an object.
    pub fn from_object(message: &Object) -> Result<Self, JsonRpcException> {
        let id = message.get("id").cloned().unwrap_or(Value::Null);

        if !is_id(&id) {
            return Err(JsonRpcException::new(
                "Invalid Request: The [id] member must be a string, number.",
                -32600,
                Some(id),
            ));
        }

        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(JsonRpcException::new(
                "Invalid Request: The [jsonrpc] member must be exactly [2.0].",
                -32600,
                Some(id),
            ));
        }

        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Err(JsonRpcException::new(
                "Invalid Request: The [method] member is required and must be a string.",
                -32600,
                Some(id),
            ));
        };

        let params = match message.get("params") {
            Some(params) => as_object(params).ok_or_else(|| {
                JsonRpcException::new(
                    "Invalid params: The [params] member must be an object.",
                    -32602,
                    Some(id.clone()),
                )
            })?,
            None => Map::new(),
        };

        Ok(Self::new(id, method, params))
    }

    /// The `cursor` parameter.
    #[must_use]
    pub fn cursor(&self) -> Option<&str> {
        self.params.get("cursor").and_then(Value::as_str)
    }

    /// A parameter, or `None` when it's missing or `null`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.params.get(key).filter(|value| !value.is_null())
    }

    /// The request's `_meta` object.
    #[must_use]
    pub fn meta(&self) -> Option<&Object> {
        match self.params.get("_meta") {
            Some(Value::Object(meta)) => Some(meta),
            _ => None,
        }
    }

    /// Whether the request comes from a legacy client, one that sends neither the protocol version
    /// nor its capabilities in `_meta`.
    #[must_use]
    pub fn is_legacy(&self) -> bool {
        let Some(meta) = self.meta() else {
            return true;
        };

        !meta.contains_key(MetaKey::ProtocolVersion.value()) && !meta.contains_key(MetaKey::ClientCapabilities.value())
    }

    /// The headers a client mirrors from the request: `Mcp-Method`, and `Mcp-Name` for requests
    /// that name a primitive.
    #[must_use]
    pub fn mirrored_headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![(RequestHeader::Method.value().to_owned(), self.method.clone())];

        if let Some(name) = self.name() {
            headers.push((
                RequestHeader::Name.value().to_owned(),
                HeaderValue::new(name).to_string(),
            ));
        }

        headers
    }

    /// The name of the primitive the request names: the tool or prompt name, or the resource URI.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.params.get(self.name_key()?).and_then(Value::as_str)
    }

    /// Whether the request's method names a primitive.
    #[must_use]
    pub fn requires_name(&self) -> bool {
        self.name_key().is_some()
    }

    fn name_key(&self) -> Option<&'static str> {
        match self.method.as_str() {
            "tools/call" | "prompts/get" => Some("name"),
            "resources/read" => Some("uri"),
            _ => None,
        }
    }

    /// The request's arguments and metadata, as handlers receive them.
    ///
    /// # Errors
    ///
    /// Fails when the `arguments` member isn't an object.
    pub fn to_request(&self) -> Result<Request, JsonRpcException> {
        let arguments = match self.params.get("arguments") {
            Some(arguments) => as_object(arguments).ok_or_else(|| {
                JsonRpcException::new(
                    "Invalid params: The [arguments] member must be an object.",
                    -32602,
                    Some(self.id.clone()),
                )
            })?,
            None => Map::new(),
        };

        Ok(Request::new(arguments, self.meta().cloned()))
    }

    /// The request as a JSON object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut message = Map::new();
        message.insert("jsonrpc".into(), "2.0".into());
        message.insert("id".into(), self.id.clone());
        message.insert("method".into(), self.method.clone().into());
        if !self.params.is_empty() {
            message.insert("params".into(), Value::Object(self.params.clone()));
        }

        Value::Object(message)
    }

    /// The request as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }
}

/// A notification: a message without an ID, which gets no response.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcNotification {
    /// The method, such as `notifications/initialized`.
    pub method: String,
    /// The parameters.
    pub params: Object,
}

impl JsonRpcNotification {
    /// A notification with a method and parameters.
    pub fn new(method: impl Into<String>, params: Object) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }

    /// Parse a decoded JSON object without an `id` member.
    ///
    /// # Errors
    ///
    /// Fails when the `jsonrpc` member isn't `2.0`, the method is missing, or the parameters
    /// aren't an object.
    pub fn from_object(message: &Object) -> Result<Self, JsonRpcException> {
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(JsonRpcException::new(
                "Invalid Request: Invalid JSON-RPC version. Must be \"2.0\".",
                -32600,
                None,
            ));
        }

        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Err(JsonRpcException::new(
                "Invalid Request: Invalid or missing \"method\". Must be a string.",
                -32600,
                None,
            ));
        };

        let params = match message.get("params") {
            Some(params) => as_object(params).ok_or_else(|| {
                JsonRpcException::new("Invalid params: The [params] member must be an object.", -32602, None)
            })?,
            None => Map::new(),
        };

        Ok(Self::new(method, params))
    }

    /// The notification as a JSON object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut message = Map::new();
        message.insert("jsonrpc".into(), "2.0".into());
        message.insert("method".into(), self.method.clone().into());
        if !self.params.is_empty() {
            message.insert("params".into(), Value::Object(self.params.clone()));
        }

        Value::Object(message)
    }

    /// The notification as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }
}

/// A message a server sends: a result, an error, or a notification.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JsonRpcResponse {
    /// The message's members, without `jsonrpc`.
    pub content: Object,
}

impl JsonRpcResponse {
    /// A response with the given members.
    #[must_use]
    pub const fn new(content: Object) -> Self {
        Self { content }
    }

    /// The result of the request with the given ID. An empty result is an empty object.
    pub fn result(id: impl Into<Value>, result: Object) -> Self {
        let mut content = Map::new();
        content.insert("id".into(), id.into());
        content.insert("result".into(), Value::Object(result));

        Self { content }
    }

    /// A notification. Empty parameters are an empty object.
    pub fn notification(method: impl Into<String>, params: Object) -> Self {
        let mut content = Map::new();
        content.insert("method".into(), Value::String(method.into()));
        content.insert("params".into(), Value::Object(params));

        Self { content }
    }

    /// An error. The response leaves the ID out when it's `None`, and the data when it's `None`.
    pub fn error(id: Option<Value>, code: impl Into<i64>, message: impl Into<String>, data: Option<Value>) -> Self {
        let mut error = Map::new();
        error.insert("code".into(), code.into().into());
        error.insert("message".into(), Value::String(message.into()));
        if let Some(data) = data {
            error.insert("data".into(), data);
        }

        let mut content = Map::new();
        if let Some(id) = id {
            content.insert("id".into(), id);
        }
        content.insert("error".into(), Value::Object(error));

        Self { content }
    }

    /// Whether the message is a notification rather than a response to a request.
    #[must_use]
    pub fn is_notification(&self) -> bool {
        self.content.contains_key("method")
    }

    /// The message as a JSON object, with `jsonrpc` first.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut message = Map::new();
        message.insert("jsonrpc".into(), "2.0".into());
        for (key, value) in &self.content {
            message.insert(key.clone(), value.clone());
        }

        Value::Object(message)
    }

    /// The message as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }
}

/// The error data of an unsupported protocol version.
pub(crate) fn unsupported_version_data(supported: &[String], requested: &Value) -> Value {
    json!({ "supported": supported, "requested": requested })
}

/// A header value, which travels Base64-encoded as `=?base64?...?=` when it can't be sent as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderValue {
    /// The decoded value.
    pub value: String,
}

const BASE64_PREFIX: &str = "=?base64?";
const BASE64_SUFFIX: &str = "?=";

impl HeaderValue {
    /// A decoded value.
    pub fn new(value: impl Into<String>) -> Self {
        Self { value: value.into() }
    }

    /// The value a header carries, decoding Base64 when the header uses the encoded form.
    #[must_use]
    pub fn from_header(header: &str) -> Self {
        if !is_base64(header) {
            return Self::new(header);
        }

        let encoded = &header[BASE64_PREFIX.len()..header.len() - BASE64_SUFFIX.len()];
        let decoded = valid_base64(encoded)
            .then(|| BASE64.decode(encoded).ok())
            .flatten()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());

        Self::new(decoded.unwrap_or_else(|| header.to_owned()))
    }

    /// Whether a value holds only printable ASCII and tabs.
    #[must_use]
    pub fn is_safe(value: &str) -> bool {
        value.bytes().all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
    }

    /// Whether the decoded value equals `value`.
    #[must_use]
    pub fn matches(&self, value: &str) -> bool {
        self.value == value
    }
}

fn is_base64(value: &str) -> bool {
    value.len() >= BASE64_PREFIX.len() + BASE64_SUFFIX.len()
        && value.starts_with(BASE64_PREFIX)
        && value.ends_with(BASE64_SUFFIX)
}

fn valid_base64(encoded: &str) -> bool {
    let bytes = encoded.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return false;
    }
    let alphabet = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
    let padding = bytes.iter().rev().take_while(|byte| **byte == b'=').count();
    if padding > 2 {
        return false;
    }
    bytes[..bytes.len() - padding].iter().all(|byte| alphabet(*byte))
}

/// The value as sent in a header: as is when it's printable ASCII without surrounding whitespace,
/// and Base64-encoded otherwise.
impl fmt::Display for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.value.as_bytes();
        let plain = !is_base64(&self.value)
            && !bytes.is_empty()
            && (0x21..=0x7e).contains(&bytes[0])
            && (0x21..=0x7e).contains(&bytes[bytes.len() - 1])
            && Self::is_safe(&self.value);

        if plain {
            return f.write_str(&self.value);
        }

        write!(f, "{BASE64_PREFIX}{}{BASE64_SUFFIX}", BASE64.encode(&self.value))
    }
}
