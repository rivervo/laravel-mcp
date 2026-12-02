//! Results the server answers with: `Laravel\Mcp\Client\Schema`.

use base64::Engine;
use serde_json::{Map, Value};

use super::error;
use crate::enums::{MetaKey, ProtocolVersion};
use crate::schema::Implementation;

type Object = Map<String, Value>;

fn objects(value: Option<&Value>) -> Vec<Object> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_object().cloned()).collect())
        .unwrap_or_default()
}

/// The answer to `server/discover`: `DiscoverResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoverResult {
    /// The protocol versions the server supports.
    pub supported_versions: Vec<String>,
    /// The server's capabilities.
    pub capabilities: Object,
    /// The server, from `_meta`.
    pub server_info: Option<Implementation>,
    /// The server's instructions.
    pub instructions: Option<String>,
}

impl DiscoverResult {
    /// `DiscoverResult::from()`.
    ///
    /// # Errors
    ///
    /// Fails for a result without `supportedVersions` or `capabilities`.
    pub fn from(payload: &Object) -> laravel::Result<Self> {
        let (Some(Value::Array(versions)), Some(Value::Object(capabilities))) =
            (payload.get("supportedVersions"), payload.get("capabilities"))
        else {
            return Err(error::client("Invalid discover response from server."));
        };
        let server_info = payload
            .get("_meta")
            .and_then(|meta| meta.get(MetaKey::ServerInfo.value()))
            .and_then(Implementation::from_value);
        Ok(Self {
            supported_versions: versions.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            capabilities: capabilities.clone(),
            server_info,
            instructions: payload.get("instructions").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// The answer to `initialize`: `InitializeResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct InitializeResult {
    /// The protocol version the server chose.
    pub protocol_version: String,
    /// The server's capabilities.
    pub capabilities: Object,
    /// The server.
    pub server_info: Implementation,
    /// The server's instructions.
    pub instructions: Option<String>,
}

impl InitializeResult {
    /// `InitializeResult::from()`.
    ///
    /// # Errors
    ///
    /// Fails for a protocol version this client doesn't support, or a malformed result.
    pub fn from(payload: &Object) -> laravel::Result<Self> {
        let protocol_version = payload.get("protocolVersion").and_then(Value::as_str);
        let initialize = ProtocolVersion::initialize_supported();
        let supported: Vec<String> = initialize
            .into_iter()
            .filter(|version| ProtocolVersion::client_supported().contains(version))
            .collect();
        if !protocol_version.is_some_and(|version| supported.iter().any(|supported| supported == version)) {
            return Err(error::client(format!(
                "The server chose protocol version [{}]. This client supports [{}].",
                protocol_version.unwrap_or("none"),
                supported.join(", "),
            )));
        }
        let server_info = payload.get("serverInfo").and_then(Implementation::from_value);
        let (Some(Value::Object(capabilities)), Some(server_info)) = (payload.get("capabilities"), server_info) else {
            return Err(error::client("Invalid initialize response from server."));
        };
        Ok(Self {
            protocol_version: protocol_version.unwrap_or_default().to_owned(),
            capabilities: capabilities.clone(),
            server_info,
            instructions: payload.get("instructions").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// The answer to `tools/call`: `ToolResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    /// The content blocks.
    pub content: Vec<Object>,
    /// Whether the tool failed.
    pub is_error: bool,
    /// The structured content.
    pub structured_content: Option<Object>,
    /// The result's `_meta`.
    pub meta: Option<Object>,
}

impl ToolResult {
    /// `ToolResult::from()`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed result.
    pub fn from(result: &Object) -> laravel::Result<Self> {
        let content = result.get("content").unwrap_or(&Value::Null);
        let is_error = result.get("isError").unwrap_or(&Value::Bool(false));
        if !(content.is_array() || content.is_null()) || !is_error.is_boolean() {
            return Err(error::client("Invalid tools/call result from server."));
        }
        Ok(Self {
            content: objects(Some(content)),
            is_error: is_error.as_bool().unwrap_or_default(),
            structured_content: result.get("structuredContent").and_then(Value::as_object).cloned(),
            meta: result.get("_meta").and_then(Value::as_object).cloned(),
        })
    }

    /// The text blocks, joined: `text()`.
    #[must_use]
    pub fn text(&self) -> String {
        text_of(&self.content)
    }
}

impl std::fmt::Display for ToolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

fn text_of(blocks: &[Object]) -> String {
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect()
}

/// The answer to `prompts/get`: `PromptResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptResult {
    /// The messages.
    pub messages: Vec<Object>,
    /// The description.
    pub description: Option<String>,
    /// The result's `_meta`.
    pub meta: Option<Object>,
}

impl PromptResult {
    /// `PromptResult::from()`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed result.
    pub fn from(result: &Object) -> laravel::Result<Self> {
        let messages = result.get("messages").unwrap_or(&Value::Null);
        let description = result.get("description").unwrap_or(&Value::Null);
        if !(messages.is_array() || messages.is_null()) || !(description.is_string() || description.is_null()) {
            return Err(error::client("Invalid prompts/get result from server."));
        }
        Ok(Self {
            messages: objects(Some(messages)),
            description: description.as_str().map(str::to_owned),
            meta: result.get("_meta").and_then(Value::as_object).cloned(),
        })
    }

    /// The messages' text content, joined: `text()`.
    #[must_use]
    pub fn text(&self) -> String {
        let contents: Vec<Object> = self
            .messages
            .iter()
            .filter_map(|message| message.get("content").and_then(Value::as_object).cloned())
            .collect();
        text_of(&contents)
    }
}

impl std::fmt::Display for PromptResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

/// The answer to `resources/read`: `ResourceReadResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceReadResult {
    /// The contents.
    pub contents: Vec<Object>,
    /// The result's `_meta`.
    pub meta: Option<Object>,
}

impl ResourceReadResult {
    /// `ResourceReadResult::from()`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed result.
    pub fn from(result: &Object) -> laravel::Result<Self> {
        let contents = result.get("contents").unwrap_or(&Value::Null);
        if !(contents.is_array() || contents.is_null()) {
            return Err(error::client("Invalid resources/read result from server."));
        }
        Ok(Self {
            contents: objects(Some(contents)),
            meta: result.get("_meta").and_then(Value::as_object).cloned(),
        })
    }

    /// The first non-empty MIME type: `mimeType()`.
    #[must_use]
    pub fn mime_type(&self) -> Option<&str> {
        self.contents
            .iter()
            .filter_map(|content| content.get("mimeType").and_then(Value::as_str))
            .find(|mime| !mime.is_empty())
    }

    /// The text and decoded blobs, joined: `content()`.
    #[must_use]
    pub fn content(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for content in &self.contents {
            if let Some(text) = content.get("text").and_then(Value::as_str) {
                bytes.extend_from_slice(text.as_bytes());
            } else if let Some(blob) = content.get("blob").and_then(Value::as_str)
                && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(blob)
            {
                bytes.extend(decoded);
            }
        }
        bytes
    }
}

impl std::fmt::Display for ResourceReadResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.content()))
    }
}
