//! The primitives a server offers: [`Tool`]s the model calls, [`Resource`]s it reads, and
//! [`Prompt`]s the user picks.

use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use super::annotations::{ResourceAnnotations, ToolAnnotations};
use super::completions::CompletionResponse;
use super::support::{default_name, default_title};
use super::ui::{APP_MIME_TYPE, AppMeta, RendersApp};
use super::uri_template::UriTemplate;
use crate::enums::CacheScope;
use crate::json_rpc::Object;
use crate::request::Request;
use crate::response::Reply;
use crate::schema::{Icon, JsonSchema, Properties};

/// A function the model may call, with a JSON Schema for its input.
///
/// ```
/// use laravel_mcp::schema::{JsonSchema, Properties};
/// use laravel_mcp::{Reply, Request, Response, Tool, ToolAnnotations};
///
/// pub struct CurrentWeatherTool;
///
/// impl Tool for CurrentWeatherTool {
///     fn description(&self) -> String {
///         "Fetches the current weather forecast for a specified location.".into()
///     }
///
///     fn schema(&self, schema: &JsonSchema) -> Properties {
///         vec![("location".into(), schema.string().description("The location to get the weather for.").required())]
///     }
///
///     fn annotations(&self) -> ToolAnnotations {
///         ToolAnnotations::new().read_only()
///     }
///
///     async fn handle(&self, request: Request) -> laravel::Result<Reply> {
///         let location = request.string("location").unwrap_or_default();
///
///         Ok(Response::text(format!("The weather in {location} is sunny.")).into())
///     }
/// }
/// ```
pub trait Tool: Send + Sync + 'static {
    /// The tool's name: its type's name in kebab case unless you override it, such as
    /// `current-weather-tool`.
    fn name(&self) -> String {
        default_name::<Self>()
    }

    /// The tool's title: its type's name as a headline unless you override it.
    fn title(&self) -> String {
        default_title::<Self>()
    }

    /// The tool's description: its type's name as a headline unless you override it.
    fn description(&self) -> String {
        default_title::<Self>()
    }

    /// The properties of the tool's input object.
    fn schema(&self, schema: &JsonSchema) -> Properties {
        let _ = schema;
        Vec::new()
    }

    /// The properties of the tool's structured output. Without any, the tool has no output
    /// schema.
    fn output_schema(&self, schema: &JsonSchema) -> Properties {
        let _ = schema;
        Vec::new()
    }

    /// Hints about the tool's behavior.
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::new()
    }

    /// The tool's icons.
    fn icons(&self) -> Vec<Icon> {
        Vec::new()
    }

    /// The tool's `_meta`.
    fn meta(&self) -> Option<Object> {
        None
    }

    /// The app resource the tool opens, if any.
    fn renders_app(&self) -> Option<RendersApp> {
        None
    }

    /// Whether the server offers the tool for this request. Tools that return `false` are left
    /// out of `tools/list` and can't be called.
    fn should_register(&self, request: &Request) -> impl Future<Output = bool> + Send {
        let _ = request;
        async { true }
    }

    /// Run the tool.
    fn handle(&self, request: Request) -> impl Future<Output = laravel::Result<Reply>> + Send;
}

/// Data the model may read, at a URI or a [`UriTemplate`].
///
/// ```
/// use laravel_mcp::{Reply, Request, Resource, Response};
///
/// pub struct WeatherGuidelinesResource;
///
/// impl Resource for WeatherGuidelinesResource {
///     fn description(&self) -> String {
///         "Comprehensive guidelines for using the Weather API.".into()
///     }
///
///     async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
///         Ok(Response::text("Weather API Guidelines...").into())
///     }
/// }
/// ```
pub trait Resource: Send + Sync + 'static {
    /// The resource's name: its type's name in kebab case unless you override it.
    fn name(&self) -> String {
        default_name::<Self>()
    }

    /// The resource's title: its type's name as a headline unless you override it.
    fn title(&self) -> String {
        default_title::<Self>()
    }

    /// The resource's description: its type's name as a headline unless you override it.
    fn description(&self) -> String {
        default_title::<Self>()
    }

    /// The resource's URI. It's the template for a resource with a
    /// [`uri_template`](Self::uri_template), and otherwise `file://resources/<name>`, or
    /// `ui://resources/<name>` for an app resource.
    fn uri(&self) -> String {
        if let Some(template) = self.uri_template() {
            return template.to_string();
        }

        let scheme = if self.app().is_some() { "ui" } else { "file" };

        format!("{scheme}://resources/{}", default_name::<Self>())
    }

    /// The template of the URIs the resource serves, which makes the resource a resource
    /// template. The handler receives the template's variables as arguments.
    fn uri_template(&self) -> Option<UriTemplate> {
        None
    }

    /// The MIME type: `text/plain`, or `text/html;profile=mcp-app` for an app resource.
    fn mime_type(&self) -> String {
        if self.app().is_some() {
            APP_MIME_TYPE.to_owned()
        } else {
            "text/plain".to_owned()
        }
    }

    /// The resource's annotations.
    fn annotations(&self) -> ResourceAnnotations {
        ResourceAnnotations::new()
    }

    /// The resource's icons.
    fn icons(&self) -> Vec<Icon> {
        Vec::new()
    }

    /// The resource's `_meta`.
    fn meta(&self) -> Option<Object> {
        None
    }

    /// How long clients may cache reads of the resource.
    fn cacheable(&self) -> Option<Cacheable> {
        None
    }

    /// The app settings that make this an app resource, one that renders an interactive HTML
    /// interface.
    fn app(&self) -> Option<AppMeta> {
        None
    }

    /// Suggested values for one of the template's variables, or `None` when the resource doesn't
    /// offer completions.
    fn complete(
        &self,
        argument: &str,
        value: &str,
        context: &Object,
    ) -> impl Future<Output = Option<CompletionResponse>> + Send {
        let _ = (argument, value, context);
        async { None }
    }

    /// Whether the server offers the resource for this request.
    fn should_register(&self, request: &Request) -> impl Future<Output = bool> + Send {
        let _ = request;
        async { true }
    }

    /// Read the resource.
    fn handle(&self, request: Request) -> impl Future<Output = laravel::Result<Reply>> + Send;
}

/// A prompt template the user may pick, with arguments.
///
/// ```
/// use laravel_mcp::{Argument, Prompt, Reply, Request, Response};
///
/// pub struct DescribeWeatherPrompt;
///
/// impl Prompt for DescribeWeatherPrompt {
///     fn arguments(&self) -> Vec<Argument> {
///         vec![Argument::new("tone", "The tone to use in the weather description.").required()]
///     }
///
///     async fn handle(&self, request: Request) -> laravel::Result<Reply> {
///         let tone = request.string("tone").unwrap_or_default();
///
///         Ok(vec![
///             Response::text(format!("You are a weather assistant. Use a {tone} tone.")).as_assistant(),
///             Response::text("What is the current weather like in New York City?"),
///         ]
///         .into())
///     }
/// }
/// ```
pub trait Prompt: Send + Sync + 'static {
    /// The prompt's name: its type's name in kebab case unless you override it.
    fn name(&self) -> String {
        default_name::<Self>()
    }

    /// The prompt's title: its type's name as a headline unless you override it.
    fn title(&self) -> String {
        default_title::<Self>()
    }

    /// The prompt's description: its type's name as a headline unless you override it.
    fn description(&self) -> String {
        default_title::<Self>()
    }

    /// The prompt's arguments.
    fn arguments(&self) -> Vec<Argument> {
        Vec::new()
    }

    /// The prompt's icons.
    fn icons(&self) -> Vec<Icon> {
        Vec::new()
    }

    /// The prompt's `_meta`.
    fn meta(&self) -> Option<Object> {
        None
    }

    /// Suggested values for one of the arguments, or `None` when the prompt doesn't offer
    /// completions.
    fn complete(
        &self,
        argument: &str,
        value: &str,
        context: &Object,
    ) -> impl Future<Output = Option<CompletionResponse>> + Send {
        let _ = (argument, value, context);
        async { None }
    }

    /// Whether the server offers the prompt for this request.
    fn should_register(&self, request: &Request) -> impl Future<Output = bool> + Send {
        let _ = request;
        async { true }
    }

    /// Build the prompt's messages.
    fn handle(&self, request: Request) -> impl Future<Output = laravel::Result<Reply>> + Send;
}

/// An argument of a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    /// The argument's name.
    pub name: String,
    /// What the argument is for.
    pub description: String,
    /// Whether the user must give it.
    pub required: bool,
}

impl Argument {
    /// An optional argument.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            required: false,
        }
    }

    /// Make the argument required.
    #[must_use]
    pub const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// The argument as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut argument = Map::new();
        argument.insert("name".into(), self.name.clone().into());
        argument.insert("description".into(), self.description.clone().into());
        argument.insert("required".into(), self.required.into());
        argument
    }
}

/// How long and by whom a result may be cached, as `ttlMs` and `cacheScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cacheable {
    /// How long, in milliseconds. Negative values count as `0`.
    pub ttl_ms: i64,
    /// Who may cache.
    pub scope: CacheScope,
}

impl Cacheable {
    /// Cacheable for `ttl_ms` milliseconds within `scope`.
    #[must_use]
    pub const fn new(ttl_ms: i64, scope: CacheScope) -> Self {
        Self { ttl_ms, scope }
    }

    /// The hints as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut hints = Map::new();
        hints.insert("ttlMs".into(), self.ttl_ms.max(0).into());
        hints.insert("cacheScope".into(), self.scope.value().into());
        hints
    }
}

fn merge_icons(mut object: Object, icons: &[Icon]) -> Object {
    if !icons.is_empty() {
        object.insert("icons".into(), icons.iter().map(Icon::to_value).collect());
    }
    object
}

fn merge_meta(mut object: Object, meta: Option<Object>) -> Object {
    if let Some(meta) = meta.filter(|meta| !meta.is_empty()) {
        object.insert("_meta".into(), Value::Object(meta));
    }
    object
}

/// A tool's definition, as `tools/list` returns it.
pub fn tool_definition<T: Tool + ?Sized>(tool: &T) -> Object {
    let title = tool.title();
    let mut annotations = Map::new();
    annotations.insert("title".into(), title.clone().into());
    for (key, value) in tool.annotations().to_object() {
        annotations.insert(key, value);
    }

    let mut input_schema = JsonSchema.object(tool.schema(&JsonSchema)).to_object();
    if !input_schema.contains_key("properties") {
        input_schema.insert("properties".into(), Value::Object(Map::new()));
    }
    let output_schema = JsonSchema.object(tool.output_schema(&JsonSchema)).to_object();

    let mut definition = Map::new();
    definition.insert("name".into(), tool.name().into());
    definition.insert("title".into(), title.into());
    definition.insert("description".into(), tool.description().into());
    definition.insert("inputSchema".into(), Value::Object(input_schema));
    definition.insert("annotations".into(), Value::Object(annotations));
    if output_schema.contains_key("properties") {
        definition.insert("outputSchema".into(), Value::Object(output_schema));
    }

    let mut meta = tool.meta();
    if let Some(app) = tool.renders_app() {
        meta.get_or_insert_with(Map::new)
            .insert("ui".into(), Value::Object(app.to_object()));
    }

    merge_meta(merge_icons(definition, &tool.icons()), meta)
}

/// A resource's definition, as `resources/list` or `resources/templates/list` returns it. An app
/// resource's domain derives from `server_url`.
pub fn resource_definition<R: Resource + ?Sized>(resource: &R, server_url: &str) -> Object {
    let annotations = resource.annotations();

    let mut definition = Map::new();
    definition.insert("name".into(), resource.name().into());
    definition.insert("title".into(), resource.title().into());
    definition.insert("description".into(), resource.description().into());
    definition.insert("mimeType".into(), resource.mime_type().into());
    if !annotations.is_empty() {
        definition.insert("annotations".into(), Value::Object(annotations.to_object()));
    }
    match resource.uri_template() {
        Some(template) => definition.insert("uriTemplate".into(), template.to_string().into()),
        None => definition.insert("uri".into(), resource.uri().into()),
    };

    let mut definition = merge_meta(merge_icons(definition, &resource.icons()), resource.meta());

    if let Some(app) = resource.app() {
        let ui = app.resolve(server_url);
        if !ui.is_empty() {
            let meta = definition.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(meta) = meta {
                meta.insert("ui".into(), Value::Object(ui));
            }
        }
    }

    definition
}

/// A prompt's definition, as `prompts/list` returns it.
pub fn prompt_definition<P: Prompt + ?Sized>(prompt: &P) -> Object {
    let mut definition = Map::new();
    definition.insert("name".into(), prompt.name().into());
    definition.insert("title".into(), prompt.title().into());
    definition.insert("description".into(), prompt.description().into());
    definition.insert(
        "arguments".into(),
        prompt
            .arguments()
            .iter()
            .map(|argument| Value::Object(argument.to_object()))
            .collect(),
    );

    merge_meta(merge_icons(definition, &prompt.icons()), prompt.meta())
}

/// A tool without its type, so a server can hold tools of many types.
pub trait DynTool: Send + Sync {
    /// See [`Tool::name`].
    fn name(&self) -> String;
    /// See [`Tool::title`].
    fn title(&self) -> String;
    /// See [`Tool::description`].
    fn description(&self) -> String;
    /// See [`Tool::annotations`].
    fn annotations(&self) -> Object;
    /// The tool's definition.
    fn to_object(&self) -> Object;
    /// See [`Tool::should_register`].
    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool>;
    /// See [`Tool::handle`].
    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>>;
}

impl<T: Tool> DynTool for T {
    fn name(&self) -> String {
        Tool::name(self)
    }

    fn title(&self) -> String {
        Tool::title(self)
    }

    fn description(&self) -> String {
        Tool::description(self)
    }

    fn annotations(&self) -> Object {
        Tool::annotations(self).to_object()
    }

    fn to_object(&self) -> Object {
        tool_definition(self)
    }

    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool> {
        Box::pin(Tool::should_register(self, request))
    }

    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>> {
        Box::pin(Tool::handle(self, request))
    }
}

/// A resource without its type.
pub trait DynResource: Send + Sync {
    /// See [`Resource::name`].
    fn name(&self) -> String;
    /// See [`Resource::title`].
    fn title(&self) -> String;
    /// See [`Resource::description`].
    fn description(&self) -> String;
    /// See [`Resource::uri`].
    fn uri(&self) -> String;
    /// See [`Resource::uri_template`].
    fn uri_template(&self) -> Option<UriTemplate>;
    /// See [`Resource::mime_type`].
    fn mime_type(&self) -> String;
    /// See [`Resource::annotations`].
    fn annotations(&self) -> Object;
    /// See [`Resource::icons`].
    fn icons(&self) -> Vec<Icon>;
    /// See [`Resource::cacheable`].
    fn cacheable(&self) -> Option<Cacheable>;
    /// See [`Resource::app`].
    fn app(&self) -> Option<AppMeta>;
    /// The resource's definition.
    fn to_object(&self, server_url: &str) -> Object;
    /// See [`Resource::complete`].
    fn complete<'a>(
        &'a self,
        argument: &'a str,
        value: &'a str,
        context: &'a Object,
    ) -> BoxFuture<'a, Option<CompletionResponse>>;
    /// See [`Resource::should_register`].
    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool>;
    /// See [`Resource::handle`].
    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>>;
}

impl<R: Resource> DynResource for R {
    fn name(&self) -> String {
        Resource::name(self)
    }

    fn title(&self) -> String {
        Resource::title(self)
    }

    fn description(&self) -> String {
        Resource::description(self)
    }

    fn uri(&self) -> String {
        Resource::uri(self)
    }

    fn uri_template(&self) -> Option<UriTemplate> {
        Resource::uri_template(self)
    }

    fn mime_type(&self) -> String {
        Resource::mime_type(self)
    }

    fn annotations(&self) -> Object {
        Resource::annotations(self).to_object()
    }

    fn icons(&self) -> Vec<Icon> {
        Resource::icons(self)
    }

    fn cacheable(&self) -> Option<Cacheable> {
        Resource::cacheable(self)
    }

    fn app(&self) -> Option<AppMeta> {
        Resource::app(self)
    }

    fn to_object(&self, server_url: &str) -> Object {
        resource_definition(self, server_url)
    }

    fn complete<'a>(
        &'a self,
        argument: &'a str,
        value: &'a str,
        context: &'a Object,
    ) -> BoxFuture<'a, Option<CompletionResponse>> {
        Box::pin(Resource::complete(self, argument, value, context))
    }

    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool> {
        Box::pin(Resource::should_register(self, request))
    }

    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>> {
        Box::pin(Resource::handle(self, request))
    }
}

/// A prompt without its type.
pub trait DynPrompt: Send + Sync {
    /// See [`Prompt::name`].
    fn name(&self) -> String;
    /// See [`Prompt::title`].
    fn title(&self) -> String;
    /// See [`Prompt::description`].
    fn description(&self) -> String;
    /// The prompt's definition.
    fn to_object(&self) -> Object;
    /// See [`Prompt::complete`].
    fn complete<'a>(
        &'a self,
        argument: &'a str,
        value: &'a str,
        context: &'a Object,
    ) -> BoxFuture<'a, Option<CompletionResponse>>;
    /// See [`Prompt::should_register`].
    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool>;
    /// See [`Prompt::handle`].
    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>>;
}

impl<P: Prompt> DynPrompt for P {
    fn name(&self) -> String {
        Prompt::name(self)
    }

    fn title(&self) -> String {
        Prompt::title(self)
    }

    fn description(&self) -> String {
        Prompt::description(self)
    }

    fn to_object(&self) -> Object {
        prompt_definition(self)
    }

    fn complete<'a>(
        &'a self,
        argument: &'a str,
        value: &'a str,
        context: &'a Object,
    ) -> BoxFuture<'a, Option<CompletionResponse>> {
        Box::pin(Prompt::complete(self, argument, value, context))
    }

    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool> {
        Box::pin(Prompt::should_register(self, request))
    }

    fn handle(&self, request: Request) -> BoxFuture<'_, laravel::Result<Reply>> {
        Box::pin(Prompt::handle(self, request))
    }
}

/// A shared tool.
pub type ToolRef = Arc<dyn DynTool>;
/// A shared resource.
pub type ResourceRef = Arc<dyn DynResource>;
/// A shared prompt.
pub type PromptRef = Arc<dyn DynPrompt>;
