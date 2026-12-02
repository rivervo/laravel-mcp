//! What a server offers, as the client lists it: `Laravel\Mcp\Client\Primitives`.

use serde_json::{Map, Value};

use super::Client;
use super::error;
use super::schema::ToolResult;
use crate::server::mirrored::{MirroredParameterException, MirroredParameters};

type Object = Map<String, Value>;

fn optional_string(payload: &Object, key: &str) -> Result<Option<String>, ()> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(()),
    }
}

fn optional_object(payload: &Object, key: &str) -> Result<Option<Object>, ()> {
    match payload.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(value)) => Ok(Some(value.clone())),
        Some(_) => Err(()),
    }
}

/// A PHP array member: missing or an array (a JSON object or list).
fn array_or_default(payload: &Object, key: &str) -> Result<Value, ()> {
    match payload.get(key) {
        None => Ok(Value::Array(Vec::new())),
        Some(value @ (Value::Object(_) | Value::Array(_))) => Ok(value.clone()),
        Some(_) => Err(()),
    }
}

fn filled_string(payload: &Object, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn as_object(value: Value) -> Object {
    match value {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// A tool of the server: `Laravel\Mcp\Client\Primitives\Tool`.
#[derive(Debug, Clone)]
pub struct Tool {
    client: Option<Client>,
    mirrored_parameters: MirroredParameters,
    /// The name.
    pub name: String,
    /// The title.
    pub title: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The input schema.
    pub input_schema: Object,
    /// The output schema.
    pub output_schema: Option<Object>,
    /// The annotations.
    pub annotations: Object,
    /// The tool's `_meta`.
    pub meta: Option<Object>,
}

/// Why [`Tool::from`] refused a payload.
#[derive(Debug)]
pub(crate) enum InvalidTool {
    Payload,
    Mirrored(MirroredParameterException),
}

impl Tool {
    /// `Tool::from($client, $payload)`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed payload, or an input schema whose mirrored parameters aren't valid.
    pub fn from(client: Option<Client>, payload: &Object) -> laravel::Result<Self> {
        Self::parse(client, payload).map_err(|invalid| match invalid {
            InvalidTool::Payload => error::client("Invalid tool payload from server."),
            InvalidTool::Mirrored(exception) => exception.into(),
        })
    }

    pub(crate) fn parse(client: Option<Client>, payload: &Object) -> Result<Self, InvalidTool> {
        let invalid = |_| InvalidTool::Payload;
        let name = filled_string(payload, "name").ok_or(InvalidTool::Payload)?;
        let input_schema = array_or_default(payload, "inputSchema").map_err(invalid)?;
        let annotations = array_or_default(payload, "annotations").map_err(invalid)?;
        let title = optional_string(payload, "title").map_err(invalid)?;
        let description = optional_string(payload, "description").map_err(invalid)?;
        let output_schema = match payload.get("outputSchema") {
            None | Some(Value::Null) => None,
            Some(Value::Object(schema)) => Some(schema.clone()),
            Some(Value::Array(items)) if items.is_empty() => Some(Map::new()),
            Some(_) => return Err(InvalidTool::Payload),
        };
        let meta = optional_object(payload, "_meta").map_err(invalid)?;
        let input_schema = as_object(input_schema);
        let mirrored_parameters = MirroredParameters::from_schema(&input_schema).map_err(InvalidTool::Mirrored)?;
        Ok(Self {
            client,
            mirrored_parameters,
            name,
            title,
            description,
            input_schema,
            output_schema,
            annotations: as_object(annotations),
            meta,
        })
    }

    /// The parameters its input schema mirrors into headers.
    #[must_use]
    pub const fn mirrored_parameters(&self) -> &MirroredParameters {
        &self.mirrored_parameters
    }

    /// Calls the tool: `call($arguments)`.
    ///
    /// # Errors
    ///
    /// Fails when the tool isn't bound to a client, or the call fails.
    pub async fn call(&self, arguments: Object) -> laravel::Result<ToolResult> {
        let Some(client) = &self.client else {
            return Err(error::client(format!("Tool [{}] is not bound to a client.", self.name)));
        };
        client.call_tool(self, arguments).await
    }
}

/// A prompt of the server: `Laravel\Mcp\Client\Primitives\Prompt`.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    /// The name.
    pub name: String,
    /// The title.
    pub title: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The arguments.
    pub arguments: Vec<Object>,
    /// The prompt's `_meta`.
    pub meta: Option<Object>,
}

impl Prompt {
    /// `Prompt::from($payload)`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed payload.
    pub fn from(payload: &Object) -> laravel::Result<Self> {
        let parse = || -> Result<Self, ()> {
            let arguments = array_or_default(payload, "arguments")?;
            Ok(Self {
                name: filled_string(payload, "name").ok_or(())?,
                title: optional_string(payload, "title")?,
                description: optional_string(payload, "description")?,
                arguments: match arguments {
                    Value::Array(items) => items.into_iter().filter_map(|item| item.as_object().cloned()).collect(),
                    Value::Object(items) => items
                        .into_iter()
                        .filter_map(|(_, item)| item.as_object().cloned())
                        .collect(),
                    _ => Vec::new(),
                },
                meta: optional_object(payload, "_meta")?,
            })
        };
        parse().map_err(|()| error::client("Invalid prompt payload from server."))
    }
}

/// A resource of the server: `Laravel\Mcp\Client\Primitives\Resource`.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    /// The URI.
    pub uri: String,
    /// The name.
    pub name: String,
    /// The title.
    pub title: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The MIME type.
    pub mime_type: Option<String>,
    /// The size in bytes.
    pub size: Option<i64>,
    /// The annotations.
    pub annotations: Object,
    /// The resource's `_meta`.
    pub meta: Option<Object>,
}

impl Resource {
    /// `Resource::from($payload)`.
    ///
    /// # Errors
    ///
    /// Fails for a malformed payload.
    pub fn from(payload: &Object) -> laravel::Result<Self> {
        let parse = || -> Result<Self, ()> {
            let size = match payload.get("size") {
                None | Some(Value::Null) => None,
                Some(Value::Number(number)) if number.is_i64() => number.as_i64(),
                Some(_) => return Err(()),
            };
            Ok(Self {
                uri: filled_string(payload, "uri").ok_or(())?,
                name: filled_string(payload, "name").ok_or(())?,
                title: optional_string(payload, "title")?,
                description: optional_string(payload, "description")?,
                mime_type: optional_string(payload, "mimeType")?,
                size,
                annotations: as_object(array_or_default(payload, "annotations")?),
                meta: optional_object(payload, "_meta")?,
            })
        };
        parse().map_err(|()| error::client("Invalid resource payload from server."))
    }
}
