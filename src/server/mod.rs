//! MCP servers: the [`Server`] trait, the primitives a server offers, and how a server answers
//! JSON-RPC messages.

pub mod annotations;
pub mod completions;
pub(crate) mod context;
pub mod methods;
pub mod mirrored;
pub mod primitives;
pub mod skills;
pub mod support;
pub mod tool_search;
pub mod ui;
pub mod uri_template;

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;
use laravel::http::HeaderMap;
use laravel::stream::StreamExt;
use serde_json::{Map, Value};

pub use self::context::{InvalidServer, ServerContext};
use self::context::{SkillEntry, ToolEntry};
pub use self::methods::{Builtin, DynMethod, Handler, MessageStream, Method, MethodResult};
pub use self::primitives::{Argument, Cacheable, Prompt, Resource, Tool};
use self::primitives::{DynPrompt, DynResource, DynTool, PromptRef, ResourceRef, ToolRef};
pub use self::skills::{DirectorySkill, Skill};
use crate::enums::{ErrorCode, Extension, MetaKey, ProtocolVersion};
use crate::json_rpc::{JsonRpcException, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, Object, is_object};
use crate::request::Identity;
use crate::schema::{Icon, Implementation};

/// The `tools` capability.
pub const CAPABILITY_TOOLS: &str = "tools";
/// The `resources` capability.
pub const CAPABILITY_RESOURCES: &str = "resources";
/// The `prompts` capability.
pub const CAPABILITY_PROMPTS: &str = "prompts";
/// The `completions` capability.
pub const CAPABILITY_COMPLETIONS: &str = "completions";

/// The methods whose results carry cache hints.
pub const CACHEABLE_METHODS: [&str; 8] = [
    "server/discover",
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
    "resources/read",
    "skills/list",
    "skills/get",
];

/// The instructions of a server that doesn't give its own, as Laravel MCP writes them.
pub const DEFAULT_INSTRUCTIONS: &str = "    This MCP server lets AI agents interact with our Laravel application.";

/// An MCP server: its name, version, instructions, and the tools, resources, prompts, and skills
/// it offers.
///
/// ```
/// use laravel_mcp::server::{Prompts, Resources, Server, Tools};
/// # use laravel_mcp::{Reply, Request, Response, Tool};
/// # pub struct CurrentWeatherTool;
/// # impl Tool for CurrentWeatherTool {
/// #     async fn handle(&self, _request: Request) -> laravel::Result<Reply> { Ok(Response::text("Sunny").into()) }
/// # }
///
/// pub struct WeatherServer;
///
/// impl Server for WeatherServer {
///     fn name(&self) -> String {
///         "Weather Server".into()
///     }
///
///     fn version(&self) -> String {
///         "1.0.0".into()
///     }
///
///     fn instructions(&self) -> String {
///         "This server provides weather information and forecasts.".into()
///     }
///
///     fn tools(&self, tools: &mut Tools) {
///         tools.add(CurrentWeatherTool);
///     }
/// }
/// ```
pub trait Server: Send + Sync + 'static {
    /// The server's name.
    fn name(&self) -> String {
        "Laravel MCP Server".into()
    }

    /// The server's version.
    fn version(&self) -> String {
        "0.0.1".into()
    }

    /// Instructions for the model on how to use the server.
    fn instructions(&self) -> String {
        DEFAULT_INSTRUCTIONS.into()
    }

    /// The server's icons.
    fn icons(&self) -> Vec<Icon> {
        Vec::new()
    }

    /// The protocol versions the server accepts in a request's `_meta`. Empty means the latest
    /// version, `2026-07-28`.
    fn supported_protocol_versions(&self) -> Vec<String> {
        Vec::new()
    }

    /// The most items a list returns at once.
    fn max_pagination_length(&self) -> usize {
        50
    }

    /// How many items a list returns when the client doesn't say.
    fn default_pagination_length(&self) -> usize {
        15
    }

    /// The tools the server offers.
    fn tools(&self, tools: &mut Tools) {
        let _ = tools;
    }

    /// The resources and resource templates the server offers.
    fn resources(&self, resources: &mut Resources) {
        let _ = resources;
    }

    /// The prompts the server offers.
    fn prompts(&self, prompts: &mut Prompts) {
        let _ = prompts;
    }

    /// The skills the server offers through the skills extension.
    fn skills(&self, skills: &mut Skills) {
        let _ = skills;
    }

    /// Add or change capabilities, such as `completions`.
    fn capabilities(&self, capabilities: &mut Capabilities) {
        let _ = capabilities;
    }

    /// Add JSON-RPC methods of your own, or replace Laravel MCP's.
    fn methods(&self, methods: &mut Methods) {
        let _ = methods;
    }

    /// Cache hints for the results of cacheable methods, such as `tools/list`.
    fn cache_hints(&self) -> HashMap<String, Cacheable> {
        HashMap::new()
    }

    /// The cache hints of every cacheable result without a hint of its own.
    fn cacheable(&self) -> Option<Cacheable> {
        None
    }

    /// Extensions the server declares besides those it detects (skills and apps).
    fn extensions(&self) -> Vec<Extension> {
        Vec::new()
    }

    /// Runs once when a transport starts the server, before it answers any message.
    fn boot(&self) {}
}

/// The tools of a server.
#[derive(Default, Clone)]
pub struct Tools(pub(crate) Vec<ToolEntry>);

impl Tools {
    /// Offer a tool.
    pub fn add(&mut self, tool: impl Tool) -> &mut Self {
        self.0.push(ToolEntry::Tool(Arc::new(tool)));
        self
    }

    /// Offer a shared tool.
    pub fn add_shared(&mut self, tool: Arc<dyn DynTool>) -> &mut Self {
        self.0.push(ToolEntry::Tool(tool));
        self
    }

    /// Offer a catalog of tools through `search_tools` and `execute_tools`, so the model finds
    /// them by searching instead of seeing every schema in `tools/list`.
    pub fn search(&mut self, catalog: impl FnOnce(&mut CatalogTools)) -> &mut Self {
        let mut tools = CatalogTools(Vec::new());
        catalog(&mut tools);
        self.0.push(ToolEntry::Search(tools.0));
        self
    }

    /// How many tools `tools/list` returns when each of them registers. A [search](Tools::search)
    /// catalog counts as its two tools, `search_tools` and `execute_tools`.
    ///
    /// A test can check with it that `tools/list` leaves none of a server's tools out:
    ///
    /// ```
    /// # use laravel_mcp::server::{Server, Tools};
    /// # struct WeatherServer;
    /// # impl Server for WeatherServer {}
    /// # let listed = 0;
    /// let mut tools = Tools::default();
    /// WeatherServer.tools(&mut tools);
    ///
    /// assert_eq!(listed, tools.len());
    /// ```
    #[must_use]
    pub fn len(&self) -> usize {
        self.0
            .iter()
            .map(|entry| match entry {
                ToolEntry::Tool(_) => 1,
                ToolEntry::Search(_) => 2,
            })
            .sum()
    }

    /// Whether the server offers no tools.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The tools of a [tool search](Tools::search) catalog.
#[derive(Default)]
pub struct CatalogTools(Vec<ToolRef>);

impl CatalogTools {
    /// Add a tool to the catalog.
    pub fn add(&mut self, tool: impl Tool) -> &mut Self {
        self.0.push(Arc::new(tool));
        self
    }
}

/// The resources of a server.
#[derive(Default, Clone)]
pub struct Resources(pub(crate) Vec<ResourceRef>);

impl Resources {
    /// Offer a resource or resource template.
    pub fn add(&mut self, resource: impl Resource) -> &mut Self {
        self.0.push(Arc::new(resource));
        self
    }

    /// Offer a shared resource.
    pub fn add_shared(&mut self, resource: Arc<dyn DynResource>) -> &mut Self {
        self.0.push(resource);
        self
    }
}

/// The prompts of a server.
#[derive(Default, Clone)]
pub struct Prompts(pub(crate) Vec<PromptRef>);

impl Prompts {
    /// Offer a prompt.
    pub fn add(&mut self, prompt: impl Prompt) -> &mut Self {
        self.0.push(Arc::new(prompt));
        self
    }

    /// Offer a shared prompt.
    pub fn add_shared(&mut self, prompt: Arc<dyn DynPrompt>) -> &mut Self {
        self.0.push(prompt);
        self
    }
}

/// The skills of a server.
#[derive(Default, Clone)]
pub struct Skills(pub(crate) Vec<SkillEntry>);

impl Skills {
    /// Offer a skill.
    pub fn add(&mut self, skill: impl Skill) -> &mut Self {
        self.0.push(SkillEntry::Skill(Arc::new(skill)));
        self
    }

    /// Offer the skill in a directory, relative to `resources` unless it's absolute.
    pub fn directory(&mut self, path: impl Into<String>) -> &mut Self {
        self.0.push(SkillEntry::Directory(path.into()));
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The capabilities a server declares.
#[derive(Debug, Clone, PartialEq)]
pub struct Capabilities(pub(crate) Object);

impl Default for Capabilities {
    fn default() -> Self {
        let mut capabilities = Map::new();
        for capability in [CAPABILITY_TOOLS, CAPABILITY_RESOURCES, CAPABILITY_PROMPTS] {
            capabilities.insert(capability.into(), serde_json::json!({ "listChanged": false }));
        }
        Self(capabilities)
    }
}

impl Capabilities {
    /// Declare a capability as an empty object, such as `completions`, or set a nested flag with
    /// "dot" notation, such as `tools.listChanged`.
    pub fn add(&mut self, key: &str) -> &mut Self {
        if key.contains('.') {
            return self.set(key, true);
        }

        self.0.insert(key.into(), Value::Object(Map::new()));
        self
    }

    /// Set a nested flag with "dot" notation, such as `customFeature.enabled`. A key without a
    /// dot declares an empty object, whatever the value.
    pub fn set(&mut self, key: &str, value: bool) -> &mut Self {
        let Some((root, child)) = key.split_once('.') else {
            self.0.insert(key.into(), Value::Object(Map::new()));
            return self;
        };

        let entry = self.0.entry(root).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        if let Value::Object(object) = entry {
            object.insert(child.into(), value.into());
        }
        self
    }

    /// Declare a capability with a value.
    pub fn insert(&mut self, key: &str, value: Value) -> &mut Self {
        self.0.insert(key.into(), value);
        self
    }

    /// Remove a capability.
    pub fn remove(&mut self, key: &str) -> &mut Self {
        self.0.shift_remove(key);
        self
    }

    /// The capabilities as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        self.0.clone()
    }
}

/// The JSON-RPC methods a server answers.
#[derive(Clone)]
pub struct Methods(pub(crate) IndexMap<String, Handler>);

impl Default for Methods {
    fn default() -> Self {
        let mut methods = IndexMap::new();
        for (name, builtin) in [
            ("tools/list", Builtin::ListTools),
            ("tools/call", Builtin::CallTool),
            ("resources/list", Builtin::ListResources),
            ("resources/read", Builtin::ReadResource),
            ("resources/templates/list", Builtin::ListResourceTemplates),
            ("prompts/list", Builtin::ListPrompts),
            ("prompts/get", Builtin::GetPrompt),
            ("completion/complete", Builtin::CompletionComplete),
            ("server/discover", Builtin::Discover),
            ("initialize", Builtin::Initialize),
            ("ping", Builtin::Ping),
            ("subscriptions/listen", Builtin::Listen),
        ] {
            methods.insert(name.to_owned(), Handler::Builtin(builtin));
        }
        Self(methods)
    }
}

impl Methods {
    /// Answer a method with a handler of your own, replacing any handler it has.
    pub fn add(&mut self, method: impl Into<String>, handler: impl Method) -> &mut Self {
        self.0.insert(method.into(), Handler::Custom(Arc::new(handler)));
        self
    }

    /// Stop answering a method.
    pub fn remove(&mut self, method: &str) -> &mut Self {
        self.0.shift_remove(method);
        self
    }

    /// The method's handler.
    #[must_use]
    pub fn get(&self, method: &str) -> Option<&Handler> {
        self.0.get(method)
    }
}

/// What a transport knows about where a message came from.
#[derive(Clone, Default)]
pub struct Origin {
    /// The HTTP request's headers, for a server on a web route.
    pub headers: Option<HeaderMap>,
    /// The URL the server answers at. Defaults to the application's URL.
    pub server_url: Option<String>,
    pub(crate) identity: Identity,
}

impl Origin {
    /// A message from a transport without HTTP, such as stdio.
    #[must_use]
    pub fn local() -> Self {
        Self::default()
    }
}

/// What a server sends back for a message.
pub enum Outcome {
    /// Nothing, for a notification.
    Nothing,
    /// One message.
    Message(String),
    /// Several messages, which the HTTP transport sends as server-sent events.
    Stream(laravel::stream::BoxStream<'static, String>),
}

impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Nothing => f.write_str("Nothing"),
            Self::Message(message) => f.debug_tuple("Message").field(message).finish(),
            Self::Stream(_) => f.write_str("Stream(..)"),
        }
    }
}

impl Outcome {
    /// Every message, in order.
    pub async fn messages(self) -> Vec<String> {
        match self {
            Self::Nothing => Vec::new(),
            Self::Message(message) => vec![message],
            Self::Stream(stream) => stream.collect().await,
        }
    }
}

/// A started server: a [`Server`] with its primitives collected, ready to answer messages.
#[derive(Clone)]
pub struct RunningServer {
    name: String,
    version: String,
    instructions: String,
    icons: Vec<Icon>,
    supported_protocol_versions: Vec<String>,
    capabilities: Object,
    extensions: Vec<Extension>,
    methods: Methods,
    tools: Vec<ToolEntry>,
    resources: Vec<ResourceRef>,
    prompts: Vec<PromptRef>,
    skills: Vec<SkillEntry>,
    max_pagination_length: usize,
    default_pagination_length: usize,
    cache_hints: HashMap<String, Cacheable>,
    cacheable: Option<Cacheable>,
}

impl std::fmt::Debug for RunningServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningServer")
            .field("name", &self.name)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl RunningServer {
    /// Start a server: boot it, collect its primitives, and detect the extensions it uses.
    #[must_use]
    pub fn start(server: &dyn Server) -> Self {
        server.boot();

        let mut tools = Tools::default();
        server.tools(&mut tools);
        let mut resources = Resources::default();
        server.resources(&mut resources);
        let mut prompts = Prompts::default();
        server.prompts(&mut prompts);
        let mut skills = Skills::default();
        server.skills(&mut skills);
        let mut capabilities = Capabilities::default();
        server.capabilities(&mut capabilities);
        let mut methods = Methods::default();
        server.methods(&mut methods);

        let mut extensions = server.extensions();

        if resources.0.iter().any(|resource| resource.app().is_some()) {
            extensions.push(Extension::Ui);
        }

        if !skills.is_empty() {
            extensions.push(Extension::Skills);
            if !capabilities.0.contains_key(CAPABILITY_RESOURCES) {
                capabilities
                    .0
                    .insert(CAPABILITY_RESOURCES.into(), Value::Object(Map::new()));
            }
            methods
                .0
                .insert("skills/list".into(), Handler::Builtin(Builtin::ListSkills));
            methods
                .0
                .insert("skills/get".into(), Handler::Builtin(Builtin::GetSkill));
        }

        Self {
            name: server.name(),
            version: server.version(),
            instructions: server.instructions(),
            icons: server.icons(),
            supported_protocol_versions: server.supported_protocol_versions(),
            capabilities: capabilities.0,
            extensions,
            methods,
            tools: tools.0,
            resources: resources.0,
            prompts: prompts.0,
            skills: skills.0,
            max_pagination_length: server.max_pagination_length(),
            default_pagination_length: server.default_pagination_length(),
            cache_hints: server.cache_hints(),
            cacheable: server.cacheable(),
        }
    }

    /// The server's name, version, and icons.
    #[must_use]
    pub fn implementation(&self) -> Implementation {
        let mut implementation = Implementation::new(&self.name, &self.version);
        implementation.icons = self.icons.clone();
        implementation
    }

    /// The server's capabilities, with its extensions.
    #[must_use]
    pub fn resolved_capabilities(&self) -> Object {
        let mut capabilities = self.capabilities.clone();
        if !self.extensions.is_empty() {
            let extensions: Object = self
                .extensions
                .iter()
                .map(|extension| (extension.value().to_owned(), Value::Object(Map::new())))
                .collect();
            capabilities.insert("extensions".into(), Value::Object(extensions));
        }
        capabilities
    }

    /// The context a message is handled in.
    #[must_use]
    pub fn create_context(&self, origin: &Origin) -> ServerContext {
        let supported = if self.supported_protocol_versions.is_empty() {
            ProtocolVersion::server_supported()
        } else {
            self.supported_protocol_versions.clone()
        };

        let server_url = origin.server_url.clone().unwrap_or_else(|| {
            if laravel::context::Context::current().is_some() {
                laravel::config().app.url.clone()
            } else {
                "http://localhost".to_owned()
            }
        });

        ServerContext::new(
            supported,
            self.resolved_capabilities(),
            self.implementation(),
            self.instructions.clone(),
            self.max_pagination_length,
            self.default_pagination_length,
            self.tools.clone(),
            self.resources.clone(),
            self.prompts.clone(),
            self.skills.clone(),
            origin.headers.clone(),
            server_url,
        )
    }

    /// Answer a raw JSON-RPC message.
    ///
    /// # Errors
    ///
    /// In debug mode, an error other than a JSON-RPC error stops the message instead of
    /// answering with an internal error, so the error page shows it.
    pub async fn handle(&self, raw: &str, origin: &Origin) -> laravel::Result<Outcome> {
        let context = self.create_context(origin);
        let mut request_id: Option<Value> = None;

        match self.handle_message(raw, origin, context.clone(), &mut request_id).await {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                if let Some(exception) = error.downcast_ref::<JsonRpcException>() {
                    return Ok(Outcome::Message(exception.to_json_rpc_response().to_json()));
                }

                if crate::config::debug() {
                    return Err(error);
                }

                laravel::report(error);

                Ok(Outcome::Message(
                    JsonRpcResponse::error(
                        request_id,
                        ErrorCode::InternalError,
                        "Something went wrong while processing the request.",
                        None,
                    )
                    .to_json(),
                ))
            }
        }
    }

    async fn handle_message(
        &self,
        raw: &str,
        origin: &Origin,
        context: ServerContext,
        request_id: &mut Option<Value>,
    ) -> laravel::Result<Outcome> {
        let message: Value = serde_json::from_str(raw).map_err(|_| {
            JsonRpcException::new(
                "Parse error: Invalid JSON was received by the server.",
                ErrorCode::ParseError,
                None,
            )
        })?;

        if !is_object(&message) {
            return Err(JsonRpcException::new(
                "Invalid Request: The request must be a JSON object.",
                ErrorCode::InvalidRequest,
                None,
            )
            .into());
        }
        let message = crate::json_rpc::as_object(&message).unwrap_or_default();

        if !message.contains_key("id") {
            JsonRpcNotification::from_object(&message)?;
            return Ok(Outcome::Nothing);
        }

        let request = JsonRpcRequest::from_object(&message)?;
        *request_id = Some(request.id.clone());

        if !request.is_legacy() {
            validate_protocol_meta(&request, &context)?;
        }

        let Some(handler) = self.implemented(&request) else {
            return Err(JsonRpcException::new(
                format!("The method [{}] was not found.", request.method),
                ErrorCode::MethodNotFound,
                Some(request.id.clone()),
            )
            .into());
        };

        let result = self.run_method(&handler, &request, context.clone(), origin).await?;

        let decorated = Decorator {
            request: request.clone(),
            hints: self.cache_hints(&request, &context).await,
            server_info: context.implementation.to_value(),
        };

        Ok(match result {
            MethodResult::Response(response) => Outcome::Message(decorated.apply(response).to_json()),
            MethodResult::Stream(stream) => Outcome::Stream(Box::pin(
                stream.map(move |response| decorated.apply(response).to_json()),
            )),
        })
    }

    fn implemented(&self, request: &JsonRpcRequest) -> Option<Handler> {
        let handler = self.methods.get(&request.method)?;
        let legacy_only = matches!(handler, Handler::Builtin(Builtin::Initialize | Builtin::Ping));

        (request.is_legacy() || !legacy_only).then(|| handler.clone())
    }

    /// Run a method for a request, with the request's arguments as the context's request.
    ///
    /// # Errors
    ///
    /// Fails as the method fails, or when the request's `arguments` aren't an object.
    pub async fn run_method(
        &self,
        handler: &Handler,
        request: &JsonRpcRequest,
        context: ServerContext,
        origin: &Origin,
    ) -> laravel::Result<MethodResult> {
        let mut mcp_request = request.to_request()?;
        mcp_request.identity = origin.identity.clone();
        let context = context.with_request(mcp_request);

        handler.handle(request, &context).await
    }

    /// The handler of a method.
    #[must_use]
    pub fn method(&self, method: &str) -> Option<Handler> {
        self.methods.get(method).cloned()
    }

    async fn cache_hints(&self, request: &JsonRpcRequest, context: &ServerContext) -> Option<Object> {
        if !CACHEABLE_METHODS.contains(&request.method.as_str()) {
            return None;
        }
        if request.get("inputResponses").is_some() || request.get("requestState").is_some() {
            return None;
        }

        let mut cacheable = None;
        if request.method == "resources/read"
            && let Ok(resource) = methods::resolve_resource(request.get("uri").and_then(Value::as_str), context).await
        {
            cacheable = resource.cacheable();
        }

        let cacheable = cacheable
            .or_else(|| self.cache_hints.get(&request.method).copied())
            .or(self.cacheable)
            .unwrap_or_default();

        Some(cacheable.to_object())
    }
}

/// Adds the result type, cache hints, and server info to the results of modern requests.
#[derive(Clone)]
struct Decorator {
    request: JsonRpcRequest,
    hints: Option<Object>,
    server_info: Value,
}

impl Decorator {
    fn apply(&self, mut response: JsonRpcResponse) -> JsonRpcResponse {
        if self.request.is_legacy() || !response.content.contains_key("result") {
            return response;
        }

        let mut result = match response.content.get("result") {
            Some(Value::Object(result)) => result.clone(),
            _ => Map::new(),
        };
        let meta = result.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
        if !meta.is_object() {
            *meta = Value::Object(Map::new());
        }
        if let Value::Object(meta) = meta {
            meta.insert(MetaKey::ServerInfo.value().into(), self.server_info.clone());
        }

        let mut decorated = Map::new();
        decorated.insert("resultType".into(), "complete".into());
        if let Some(hints) = &self.hints {
            for (key, value) in hints {
                decorated.insert(key.clone(), value.clone());
            }
        }
        for (key, value) in result {
            decorated.insert(key, value);
        }

        response.content.insert("result".into(), Value::Object(decorated));
        response
    }
}

fn validate_protocol_meta(request: &JsonRpcRequest, context: &ServerContext) -> Result<(), JsonRpcException> {
    let empty = Map::new();
    let meta = request.meta().unwrap_or(&empty);

    type Check = fn(&Value) -> bool;
    let checks: [(&str, Check); 2] = [
        (MetaKey::ProtocolVersion.value(), Value::is_string),
        (MetaKey::ClientCapabilities.value(), |value| match value {
            Value::Object(_) => true,
            Value::Array(items) => items.is_empty(),
            _ => false,
        }),
    ];

    for (key, valid) in checks {
        if !meta.get(key).is_some_and(valid) {
            return Err(JsonRpcException::new(
                format!("Invalid params: The request [_meta] is missing the required [{key}] member."),
                ErrorCode::InvalidParams,
                Some(request.id.clone()),
            ));
        }
    }

    let requested = &meta[MetaKey::ProtocolVersion.value()];
    let supported = &context.supported_protocol_versions;
    if !supported
        .iter()
        .any(|version| Some(version.as_str()) == requested.as_str())
    {
        return Err(JsonRpcException::new(
            "Unsupported protocol version",
            ErrorCode::UnsupportedProtocolVersion,
            Some(request.id.clone()),
        )
        .with_data(crate::json_rpc::unsupported_version_data(supported, requested)));
    }

    Ok(())
}
