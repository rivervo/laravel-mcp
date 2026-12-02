//! What tools, prompts, and resources answer with: [`Response`]s of text, structured content,
//! images, audio, blobs, resource links, and notifications, collected by a [`ResponseFactory`].

use std::fmt;
use std::pin::Pin;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use laravel::stream::{Stream, StreamExt};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::enums::Role;
use crate::json_rpc::Object;
use crate::schema::Icon;

/// A message's content.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// Text.
    Text(Text),
    /// The text copy of structured content, which a tool's result mirrors in its `content`.
    StructuredText(Text),
    /// Binary data, for resources only.
    Blob(Blob),
    /// An image.
    Image(Media),
    /// Audio.
    Audio(Media),
    /// A link to a resource, for tools and prompts.
    ResourceLink(ResourceLink),
    /// A notification the server sends while a streamed response runs.
    Notification(Notification),
}

/// Text content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// The text.
    pub text: String,
    /// The content's `_meta`.
    pub meta: Option<Object>,
}

/// Binary content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    /// The bytes.
    pub content: Vec<u8>,
    /// The content's `_meta`.
    pub meta: Option<Object>,
}

/// Image or audio content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// The raw bytes, which the protocol sends Base64-encoded.
    pub data: Vec<u8>,
    /// The MIME type, such as `image/png`.
    pub mime_type: String,
    /// The content's `_meta`.
    pub meta: Option<Object>,
}

/// A notification.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    /// The method, such as `notifications/progress`.
    pub method: String,
    /// The parameters.
    pub params: Object,
    /// The notification's `_meta`, which goes in its parameters unless they have one already.
    pub meta: Option<Object>,
}

/// A link to a resource.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceLink {
    uri: String,
    name: String,
    mime_type: Option<String>,
    title: Option<String>,
    description: Option<String>,
    size: Option<u64>,
    annotations: Object,
    icons: Vec<Icon>,
    meta: Option<Object>,
}

impl ResourceLink {
    /// A link to a URI, with the resource's name.
    pub fn new(uri: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            mime_type: None,
            title: None,
            description: None,
            size: None,
            annotations: Map::new(),
            icons: Vec::new(),
            meta: None,
        }
    }

    /// A link to a resource, with its URI, name, MIME type, title, description, annotations, and
    /// icons. The builder methods override them.
    pub fn to<R: crate::server::Resource>(resource: &R) -> Self {
        Self {
            uri: resource.uri(),
            name: resource.name(),
            mime_type: Some(resource.mime_type()),
            title: Some(resource.title()),
            description: Some(resource.description()),
            size: None,
            annotations: resource.annotations().to_object(),
            icons: resource.icons(),
            meta: None,
        }
    }

    /// Set the name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Set the MIME type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// Set the title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the description.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the size in bytes.
    #[must_use]
    pub const fn size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// Merge annotations over the link's annotations, such as `audience` or `priority`.
    #[must_use]
    pub fn annotations(mut self, annotations: Object) -> Self {
        for (key, value) in annotations {
            self.annotations.insert(key, value);
        }
        self
    }

    /// Replace the link's icons.
    #[must_use]
    pub fn icons(mut self, icons: Vec<Icon>) -> Self {
        self.icons = icons;
        self
    }

    /// The URI.
    #[must_use]
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// The link as JSON content.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut link = Map::new();
        link.insert("type".into(), "resource_link".into());
        link.insert("uri".into(), self.uri.clone().into());
        link.insert("name".into(), self.name.clone().into());
        if let Some(title) = &self.title {
            link.insert("title".into(), title.clone().into());
        }
        if let Some(description) = &self.description {
            link.insert("description".into(), description.clone().into());
        }
        if let Some(mime_type) = &self.mime_type {
            link.insert("mimeType".into(), mime_type.clone().into());
        }
        if let Some(size) = self.size {
            link.insert("size".into(), size.into());
        }
        if !self.annotations.is_empty() {
            link.insert("annotations".into(), Value::Object(self.annotations.clone()));
        }
        if !self.icons.is_empty() {
            link.insert("icons".into(), self.icons.iter().map(Icon::to_value).collect());
        }

        merge_meta(link, self.meta.as_ref())
    }
}

/// Add `_meta` to a JSON object when the meta isn't empty.
pub(crate) fn merge_meta(mut object: Object, meta: Option<&Object>) -> Value {
    if let Some(meta) = meta.filter(|meta| !meta.is_empty()) {
        object.insert("_meta".into(), Value::Object(meta.clone()));
    }

    Value::Object(object)
}

/// Content that can't go where it was used, such as a blob in a tool's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidContent(pub String);

impl fmt::Display for InvalidContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidContent {}

impl Content {
    fn meta_mut(&mut self) -> &mut Option<Object> {
        match self {
            Self::Text(text) | Self::StructuredText(text) => &mut text.meta,
            Self::Blob(blob) => &mut blob.meta,
            Self::Image(media) | Self::Audio(media) => &mut media.meta,
            Self::ResourceLink(link) => &mut link.meta,
            Self::Notification(notification) => &mut notification.meta,
        }
    }

    /// The content as JSON.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            Self::Text(text) | Self::StructuredText(text) => {
                let mut object = Map::new();
                object.insert("type".into(), "text".into());
                object.insert("text".into(), text.text.clone().into());
                merge_meta(object, text.meta.as_ref())
            }
            Self::Blob(blob) => {
                let mut object = Map::new();
                object.insert("type".into(), "blob".into());
                object.insert(
                    "blob".into(),
                    String::from_utf8_lossy(&blob.content).into_owned().into(),
                );
                merge_meta(object, blob.meta.as_ref())
            }
            Self::Image(media) | Self::Audio(media) => {
                let mut object = Map::new();
                let kind = if matches!(self, Self::Image(_)) {
                    "image"
                } else {
                    "audio"
                };
                object.insert("type".into(), kind.into());
                object.insert("data".into(), BASE64.encode(&media.data).into());
                object.insert("mimeType".into(), media.mime_type.clone().into());
                merge_meta(object, media.meta.as_ref())
            }
            Self::ResourceLink(link) => link.to_value(),
            Self::Notification(notification) => {
                let mut params = notification.params.clone();
                if let Some(meta) = notification.meta.as_ref().filter(|meta| !meta.is_empty())
                    && !params.contains_key("_meta")
                {
                    params.insert("_meta".into(), Value::Object(meta.clone()));
                }
                let mut object = Map::new();
                object.insert("method".into(), notification.method.clone().into());
                object.insert("params".into(), Value::Object(params));
                Value::Object(object)
            }
        }
    }

    /// The content in a tool's result.
    ///
    /// # Errors
    ///
    /// Fails for a blob, which tools may not return.
    pub fn to_tool(&self) -> Result<Value, InvalidContent> {
        match self {
            Self::Blob(_) => Err(InvalidContent("Blob content may not be used in tools.".into())),
            _ => Ok(self.to_value()),
        }
    }

    /// The content of a prompt's message.
    ///
    /// # Errors
    ///
    /// Fails for a blob, which prompts may not return.
    pub fn to_prompt(&self) -> Result<Value, InvalidContent> {
        match self {
            Self::Blob(_) => Err(InvalidContent("Blob content may not be used in prompts.".into())),
            _ => Ok(self.to_value()),
        }
    }

    /// The content of a resource read, given the resource's URI and MIME type.
    ///
    /// # Errors
    ///
    /// Fails for a resource link, which resources may not return.
    pub fn to_resource(&self, uri: &str, mime_type: &str) -> Result<Value, InvalidContent> {
        let mut object = Map::new();
        let meta = match self {
            Self::Text(text) | Self::StructuredText(text) => {
                object.insert("text".into(), text.text.clone().into());
                object.insert("uri".into(), uri.into());
                object.insert("mimeType".into(), mime_type.into());
                text.meta.as_ref()
            }
            Self::Blob(blob) => {
                object.insert("blob".into(), BASE64.encode(&blob.content).into());
                object.insert("uri".into(), uri.into());
                object.insert("mimeType".into(), mime_type.into());
                blob.meta.as_ref()
            }
            Self::Image(media) | Self::Audio(media) => {
                object.insert("blob".into(), BASE64.encode(&media.data).into());
                object.insert("uri".into(), uri.into());
                object.insert("mimeType".into(), media.mime_type.clone().into());
                media.meta.as_ref()
            }
            Self::ResourceLink(_) => {
                return Err(InvalidContent(
                    "ResourceLink content may not be used in resources.".into(),
                ));
            }
            Self::Notification(_) => return Ok(self.to_value()),
        };

        Ok(merge_meta(object, meta))
    }
}

/// The content as text: the text, the raw bytes of binary content, the URI of a link, or the
/// method of a notification.
impl fmt::Display for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) | Self::StructuredText(text) => f.write_str(&text.text),
            Self::Blob(blob) => f.write_str(&String::from_utf8_lossy(&blob.content)),
            Self::Image(media) | Self::Audio(media) => f.write_str(&String::from_utf8_lossy(&media.data)),
            Self::ResourceLink(link) => f.write_str(&link.uri),
            Self::Notification(notification) => f.write_str(&notification.method),
        }
    }
}

/// One message of an answer.
///
/// ```
/// use laravel_mcp::Response;
///
/// let response = Response::text("It's 18°C and sunny in Paris.").with_meta("source", "weather-api");
///
/// assert!(!response.is_error());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    content: Content,
    role: Role,
    is_error: bool,
}

impl Response {
    const fn new(content: Content) -> Self {
        Self {
            content,
            role: Role::User,
            is_error: false,
        }
    }

    /// A notification for a streamed answer to send before its result.
    #[must_use]
    pub fn notification(method: impl Into<String>, params: Object) -> Self {
        Self::new(Content::Notification(Notification {
            method: method.into(),
            params,
            meta: None,
        }))
    }

    /// A `notifications/progress` notification. The server adds the request's progress token,
    /// and drops the notification when the request has none.
    #[must_use]
    pub fn progress(progress: impl Into<Value>, total: Option<Value>, message: Option<&str>) -> Self {
        let mut params = Map::new();
        params.insert("progress".into(), progress.into());
        if let Some(total) = total.filter(|total| !total.is_null()) {
            params.insert("total".into(), total);
        }
        if let Some(message) = message {
            params.insert("message".into(), message.into());
        }

        Self::notification("notifications/progress", params)
    }

    /// Text.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(Content::Text(Text {
            text: text.into(),
            meta: None,
        }))
    }

    /// The text of an HTML file. A relative path is relative to the application's `resources`
    /// directory.
    ///
    /// # Errors
    ///
    /// Fails when the file doesn't exist or can't be read.
    pub fn html(path: &str) -> laravel::Result<Self> {
        let path = std::path::Path::new(path);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            laravel::config().app.resource_path(path)
        };

        if !path.is_file() {
            return Err(laravel::Error::msg(format!(
                "File not found at path [{}].",
                path.display()
            )));
        }

        Ok(Self::text(std::fs::read_to_string(&path)?))
    }

    /// The rendered text of a view.
    ///
    /// # Errors
    ///
    /// Fails when the view doesn't render.
    pub fn view(name: impl Into<String>, data: impl laravel::view::IntoViewData) -> laravel::Result<Self> {
        let html = laravel::view::view(name, data).render()?;

        Ok(Self::text(html.to_string()))
    }

    /// A value as compact JSON text.
    ///
    /// # Errors
    ///
    /// Fails when the value doesn't serialize.
    pub fn json(content: &impl Serialize) -> Result<Self, serde_json::Error> {
        Ok(Self::text(serde_json::to_string(content)?))
    }

    /// Binary content, for resources.
    #[must_use]
    pub fn blob(content: impl Into<Vec<u8>>) -> Self {
        Self::new(Content::Blob(Blob {
            content: content.into(),
            meta: None,
        }))
    }

    /// Structured content, which a tool returns as `structuredContent` with a JSON text copy in
    /// its `content`.
    ///
    /// # Panics
    ///
    /// Panics when the content is empty or doesn't serialize to a JSON object.
    #[must_use]
    pub fn structured(content: impl Serialize) -> ResponseFactory {
        let value = match serde_json::to_value(content) {
            Ok(value) => value,
            Err(error) => panic!("Invalid structured content: {error}"),
        };
        let object = match value {
            Value::Object(object) => object,
            Value::Array(items) if items.is_empty() => Map::new(),
            _ => panic!("Invalid structured content: the content must be a JSON object."),
        };
        assert!(!object.is_empty(), "Structured content cannot be empty.");

        let text = Value::Object(object.clone()).to_string();
        let response = Self::new(Content::StructuredText(Text { text, meta: None }));

        ResponseFactory::new(vec![response]).with_structured_content(object)
    }

    /// Error text. A tool's result with an error response has `isError: true`.
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(text)
        }
    }

    /// Several responses as one answer.
    #[must_use]
    pub fn make(responses: Vec<Self>) -> ResponseFactory {
        ResponseFactory::new(responses)
    }

    /// Add a key to the content's `_meta`.
    #[must_use]
    pub fn with_meta(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.content
            .meta_mut()
            .get_or_insert_with(Map::new)
            .insert(key.into(), value.into());
        self
    }

    /// Merge keys into the content's `_meta`.
    #[must_use]
    pub fn with_meta_map(mut self, meta: Object) -> Self {
        let current = self.content.meta_mut().get_or_insert_with(Map::new);
        for (key, value) in meta {
            current.insert(key, value);
        }
        self
    }

    /// Audio, such as `audio/wav`.
    #[must_use]
    pub fn audio(data: impl Into<Vec<u8>>, mime_type: impl Into<String>) -> Self {
        Self::new(Content::Audio(Media {
            data: data.into(),
            mime_type: mime_type.into(),
            meta: None,
        }))
    }

    /// An image, such as `image/png`.
    #[must_use]
    pub fn image(data: impl Into<Vec<u8>>, mime_type: impl Into<String>) -> Self {
        Self::new(Content::Image(Media {
            data: data.into(),
            mime_type: mime_type.into(),
            meta: None,
        }))
    }

    /// A link to a resource.
    #[must_use]
    pub fn resource_link(link: ResourceLink) -> Self {
        Self::new(Content::ResourceLink(link))
    }

    /// An image or audio file from a storage disk, or the default disk when `disk` is `None`.
    /// Without a MIME type, the disk detects it.
    ///
    /// # Errors
    ///
    /// Fails when the file doesn't exist, the MIME type can't be found, or the file is neither an
    /// image nor audio.
    pub async fn from_storage(path: &str, disk: Option<&str>, mime_type: Option<&str>) -> laravel::Result<Self> {
        let storage = match disk {
            Some(disk) => laravel::storage::disk(disk)?,
            None => laravel::storage::default_disk()?,
        };

        let data = storage
            .get(path)
            .await
            .map_err(|_| laravel::Error::msg(format!("File not found at path [{path}].")))?;

        let mime_type = match mime_type {
            Some(mime_type) => mime_type.to_owned(),
            None => storage
                .mime_type(path)
                .await?
                .filter(|mime_type| !mime_type.is_empty())
                .ok_or_else(|| laravel::Error::msg(format!("Unable to determine MIME type for [{path}].")))?,
        };

        if mime_type.starts_with("image/") {
            Ok(Self::image(data.to_vec(), mime_type))
        } else if mime_type.starts_with("audio/") {
            Ok(Self::audio(data.to_vec(), mime_type))
        } else {
            Err(laravel::Error::msg(format!(
                "Unsupported MIME type [{mime_type}] for [{path}]."
            )))
        }
    }

    /// The same response, from the assistant.
    #[must_use]
    pub fn as_assistant(self) -> Self {
        Self {
            role: Role::Assistant,
            ..self
        }
    }

    /// The content.
    #[must_use]
    pub const fn content(&self) -> &Content {
        &self.content
    }

    /// Whether the response is a notification.
    #[must_use]
    pub const fn is_notification(&self) -> bool {
        matches!(self.content, Content::Notification(_))
    }

    /// Whether the response is an error.
    #[must_use]
    pub const fn is_error(&self) -> bool {
        self.is_error
    }

    /// Who the message is from.
    #[must_use]
    pub const fn role(&self) -> Role {
        self.role
    }
}

/// Several responses, with result-level `_meta` and structured content.
///
/// ```
/// use laravel_mcp::Response;
/// use serde_json::json;
///
/// let factory = Response::structured(json!({ "temperature": 18 })).with_meta("source", "weather-api");
///
/// assert_eq!(factory.structured_content().unwrap()["temperature"], 18);
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResponseFactory {
    responses: Vec<Response>,
    meta: Option<Object>,
    structured_content: Option<Object>,
}

impl ResponseFactory {
    /// A factory with the given responses.
    #[must_use]
    pub const fn new(responses: Vec<Response>) -> Self {
        Self {
            responses,
            meta: None,
            structured_content: None,
        }
    }

    /// Add a key to the result's `_meta`.
    #[must_use]
    pub fn with_meta(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.meta.get_or_insert_with(Map::new).insert(key.into(), value.into());
        self
    }

    /// Merge keys into the result's `_meta`.
    #[must_use]
    pub fn with_meta_map(mut self, meta: Object) -> Self {
        let current = self.meta.get_or_insert_with(Map::new);
        for (key, value) in meta {
            current.insert(key, value);
        }
        self
    }

    /// Merge keys into the result's structured content.
    #[must_use]
    pub fn with_structured_content(mut self, content: Object) -> Self {
        let current = self.structured_content.get_or_insert_with(Map::new);
        for (key, value) in content {
            current.insert(key, value);
        }
        self
    }

    /// The responses.
    #[must_use]
    pub fn responses(&self) -> &[Response] {
        &self.responses
    }

    /// The result's `_meta`.
    #[must_use]
    pub const fn meta(&self) -> Option<&Object> {
        self.meta.as_ref()
    }

    /// The result's structured content.
    #[must_use]
    pub const fn structured_content(&self) -> Option<&Object> {
        self.structured_content.as_ref()
    }

    pub(crate) fn merge_meta(&self, object: Object) -> Object {
        match merge_meta(object, self.meta.as_ref()) {
            Value::Object(object) => object,
            _ => unreachable!(),
        }
    }

    pub(crate) fn merge_structured_content(&self, mut object: Object) -> Object {
        if let Some(content) = &self.structured_content {
            object.insert("structuredContent".into(), Value::Object(content.clone()));
        }
        object
    }
}

/// A stream of answers that a handler yields one at a time, so the server can send its
/// notifications before the result.
pub type ReplyStream = Pin<Box<dyn Stream<Item = laravel::Result<Reply>> + Send>>;

/// What a tool, prompt, or resource handler returns: one response, several, a
/// [`ResponseFactory`], or a stream that yields notifications before its responses.
///
/// ```
/// use laravel_mcp::{Reply, Response};
/// use laravel::stream::try_stream;
///
/// let reply: Reply = Response::text("Done.").into();
///
/// let streamed = Reply::stream(try_stream! {
///     for step in 1..=3 {
///         yield Response::progress(step, Some(3.into()), None);
///     }
///
///     yield Response::text("Imported every row.");
/// });
/// # let _ = (reply, streamed);
/// ```
pub enum Reply {
    /// One response.
    Response(Response),
    /// Several responses.
    Responses(Vec<Response>),
    /// A factory.
    Factory(ResponseFactory),
    /// A stream of answers.
    Stream(ReplyStream),
}

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Response(response) => f.debug_tuple("Response").field(response).finish(),
            Self::Responses(responses) => f.debug_tuple("Responses").field(responses).finish(),
            Self::Factory(factory) => f.debug_tuple("Factory").field(factory).finish(),
            Self::Stream(_) => f.write_str("Stream(..)"),
        }
    }
}

impl Reply {
    /// A stream of answers, such as `Response`s built with `try_stream!`.
    pub fn stream<S, R>(stream: S) -> Self
    where
        S: Stream<Item = laravel::Result<R>> + Send + 'static,
        R: Into<Self>,
    {
        Self::Stream(Box::pin(stream.map(|item| item.map(Into::into))))
    }
}

/// Text that holds a NUL byte is binary, so it becomes a blob.
fn text_or_blob(text: String) -> Response {
    if text.contains('\0') {
        Response::blob(text.into_bytes())
    } else {
        Response::text(text)
    }
}

impl From<Response> for Reply {
    fn from(response: Response) -> Self {
        Self::Response(response)
    }
}

impl From<Vec<Response>> for Reply {
    fn from(responses: Vec<Response>) -> Self {
        Self::Responses(responses)
    }
}

impl From<ResponseFactory> for Reply {
    fn from(factory: ResponseFactory) -> Self {
        Self::Factory(factory)
    }
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self::Response(text_or_blob(text))
    }
}

impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        Self::Response(text_or_blob(text.to_owned()))
    }
}

impl From<Vec<String>> for Reply {
    fn from(texts: Vec<String>) -> Self {
        Self::Responses(texts.into_iter().map(text_or_blob).collect())
    }
}
