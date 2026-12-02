//! The MCP client: connect to MCP servers, over HTTP or a subprocess, and use their tools,
//! prompts and resources. A port of `Laravel\Mcp\Client`, `WebClient` and `Laravel\Mcp\Client\*`.
//!
//! ```no_run
//! use laravel_mcp::client::Client;
//!
//! # async fn example() -> laravel::Result<()> {
//! let github = Client::web("https://api.githubcopilot.com/mcp/").with_token("secret");
//! for (name, tool) in github.tools(None, None).await? {
//!     println!("{name}: {}", tool.description.unwrap_or_default());
//! }
//!
//! let playwright = Client::local("npx", ["-y", "@playwright/mcp@latest", "--headless"], [("CI", "1")]);
//! let result = playwright.call_tool("browser_navigate", serde_json::Map::new()).await?;
//! # Ok(()) }
//! ```
//!
//! Named clients come from the `mcp.clients` configuration or [`Mcp::register_client`](crate::Mcp::register_client),
//! and are shared: [`client`](crate::client::client)`("github")`.

mod cache;
pub mod error;
pub(crate) mod manager;
mod methods;
pub mod oauth;
mod primitives;
mod protocol;
pub mod schema;
pub mod transport;

use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

pub use self::cache::{MAX_TTL_MS, ResponseCache};
pub use self::error::ClientError;
pub use self::manager::{AnyClient, CacheConfig, ClientConfig, ClientManager, OAuthClientConfig, client};
use self::methods::{CallTool, Simple, fetch_list};
use self::oauth::{OAuthClient, OAuthConfig};
pub use self::primitives::{Prompt, Resource, Tool};
use self::protocol::Protocol;
pub use self::schema::{DiscoverResult, InitializeResult, PromptResult, ResourceReadResult, ToolResult};
pub use self::transport::{HttpTransport, StdioTransport, Token, Transport};
use crate::enums::{ErrorCode, ProtocolVersion};
use crate::json_rpc::JsonRpcException;
use crate::schema::Implementation;

type Object = Map<String, Value>;
type Pending = Box<dyn FnOnce(&mut Protocol) + Send>;

struct Inner {
    protocol: tokio::sync::Mutex<Protocol>,
    pending: Mutex<Vec<Pending>>,
    client_info: Implementation,
    settings: Mutex<Settings>,
}

#[derive(Clone, Default)]
struct Settings {
    name: Option<String>,
    only_tools: Option<Vec<String>>,
    except_tools: Vec<String>,
}

/// A connection to an MCP server: `Laravel\Mcp\Client`. Cloning it shares the connection.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("client_info", &self.inner.client_info)
            .finish_non_exhaustive()
    }
}

/// `defaultClientInfo()`: the application's name, version `0.0.1`.
fn default_client_info() -> Implementation {
    let name = laravel::context::Context::current()
        .map(|_| laravel::config().app.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Laravel MCP Client".to_owned());
    Implementation::new(name, "0.0.1")
}

/// `Str::is()`: whether `name` matches one of the patterns, `*` matching anything.
fn matches_any(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|pattern| {
        if pattern == name {
            return true;
        }
        let expression = format!("^{}$", regex::escape(pattern).replace(r"\*", ".*"));
        regex::Regex::new(&format!("(?s){expression}")).is_ok_and(|regex| regex.is_match(name))
    })
}

impl Client {
    /// A client over a transport: `new Client($transport, $clientInfo)`.
    pub fn new(transport: impl Transport + 'static, client_info: Option<Implementation>) -> Self {
        Self::from_boxed(Box::new(transport), client_info, None)
    }

    fn from_boxed(
        transport: Box<dyn Transport>,
        client_info: Option<Implementation>,
        pinned: Option<ProtocolVersion>,
    ) -> Self {
        let client_info = client_info.unwrap_or_else(default_client_info);
        Self {
            inner: Arc::new(Inner {
                protocol: tokio::sync::Mutex::new(Protocol::new(transport, client_info.clone(), pinned)),
                pending: Mutex::new(Vec::new()),
                client_info,
                settings: Mutex::new(Settings::default()),
            }),
        }
    }

    /// A server run as a subprocess: `Client::local($command, $args, $env)`.
    pub fn local<A, K, V>(
        command: impl Into<String>,
        args: impl IntoIterator<Item = A>,
        env: impl IntoIterator<Item = (K, V)>,
    ) -> Self
    where
        A: Into<String>,
        K: Into<String>,
        V: Into<String>,
    {
        let args = args.into_iter().map(Into::into).collect();
        let env = env.into_iter().map(|(key, value)| (key.into(), value.into())).collect();
        Self::new(StdioTransport::new(command, args, env), None)
    }

    /// A server behind a URL: `Client::web($url)`.
    pub fn web(url: impl Into<String>) -> WebClient {
        WebClient {
            client: Self::new(HttpTransport::new(url), None),
            oauth: None,
        }
    }

    /// The client's name and version.
    #[must_use]
    pub fn client_info(&self) -> &Implementation {
        &self.inner.client_info
    }

    /// Runs `change` on the protocol now, or before its next use when it's busy.
    fn configure(&self, change: impl FnOnce(&mut Protocol) + Send + 'static) {
        match self.inner.protocol.try_lock() {
            Ok(mut protocol) => {
                self.apply_pending(&mut protocol);
                change(&mut protocol);
            }
            Err(_) => self
                .inner
                .pending
                .lock()
                .expect("the client's settings")
                .push(Box::new(change)),
        }
    }

    fn apply_pending(&self, protocol: &mut Protocol) {
        let pending: Vec<Pending> = std::mem::take(&mut *self.inner.pending.lock().expect("the client's settings"));
        for change in pending {
            change(protocol);
        }
    }

    async fn protocol(&self) -> tokio::sync::MutexGuard<'_, Protocol> {
        let mut protocol = self.inner.protocol.lock().await;
        self.apply_pending(&mut protocol);
        protocol
    }

    fn settings(&self) -> Settings {
        self.inner.settings.lock().expect("the client's settings").clone()
    }

    pub(crate) fn set_name(self, name: Option<String>) -> Self {
        self.inner.settings.lock().expect("the client's settings").name = name;
        self
    }

    /// The name it's registered under, for a named client.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        self.settings().name
    }

    /// Caches cacheable results as the server's hints say: `withCache($store, $for)`.
    #[must_use]
    pub fn with_cache(self, store: Option<String>, for_: Option<String>) -> Self {
        self.configure(move |protocol| protocol.use_cache(Some(ResponseCache::new(store, for_))));
        self
    }

    /// Stops caching: `withoutCache()`.
    #[must_use]
    pub fn without_cache(self) -> Self {
        self.configure(|protocol| protocol.use_cache(None));
        self
    }

    /// How long to wait for the server: `withTimeout($seconds)`.
    #[must_use]
    pub fn with_timeout(self, seconds: f64) -> Self {
        self.configure(move |protocol| protocol.transport.set_timeout_seconds(seconds));
        self
    }

    /// Offers only these tools, `*` matching anything: `onlyTools($tools)`.
    #[must_use]
    pub fn only_tools<S: Into<String>>(self, tools: impl IntoIterator<Item = S>) -> Self {
        self.inner.settings.lock().expect("the client's settings").only_tools =
            Some(tools.into_iter().map(Into::into).collect());
        self
    }

    /// Hides these tools, `*` matching anything: `exceptTools($tools)`.
    #[must_use]
    pub fn except_tools<S: Into<String>>(self, tools: impl IntoIterator<Item = S>) -> Self {
        self.inner.settings.lock().expect("the client's settings").except_tools =
            tools.into_iter().map(Into::into).collect();
        self
    }

    /// Whether the client offers the tool: `allowsTool($name)`.
    #[must_use]
    pub fn allows_tool(&self, name: &str) -> bool {
        let settings = self.settings();
        settings.only_tools.as_ref().is_none_or(|only| matches_any(only, name))
            && !matches_any(&settings.except_tools, name)
    }

    /// Connects and negotiates the protocol: `connect()`.
    ///
    /// # Errors
    ///
    /// Fails when the server can't be reached or no protocol version fits.
    pub async fn connect(&self) -> laravel::Result<&Self> {
        self.protocol().await.connect().await?;
        Ok(self)
    }

    /// Disconnects: `disconnect()`.
    pub async fn disconnect(&self) {
        self.protocol().await.disconnect().await;
    }

    /// Whether it's connected: `connected()`.
    pub async fn connected(&self) -> bool {
        self.protocol().await.connected()
    }

    /// The `initialize` handshake's result: `initializeResult()`.
    pub async fn initialize_result(&self) -> Option<InitializeResult> {
        self.protocol().await.initialize_result()
    }

    /// The `server/discover` handshake's result: `discoverResult()`.
    pub async fn discover_result(&self) -> Option<DiscoverResult> {
        self.protocol().await.discover_result()
    }

    /// The server's capabilities: `capabilities()`.
    ///
    /// # Errors
    ///
    /// Fails when the client can't connect.
    pub async fn capabilities(&self) -> laravel::Result<Object> {
        let mut protocol = self.protocol().await;
        protocol.connect().await?;
        Ok(protocol.capabilities())
    }

    /// The server: `serverInfo()`.
    ///
    /// # Errors
    ///
    /// Fails when the client can't connect.
    pub async fn server_info(&self) -> laravel::Result<Option<Implementation>> {
        let mut protocol = self.protocol().await;
        protocol.connect().await?;
        Ok(protocol.server_info())
    }

    /// The server's instructions: `instructions()`.
    ///
    /// # Errors
    ///
    /// Fails when the client can't connect.
    pub async fn instructions(&self) -> laravel::Result<Option<String>> {
        let mut protocol = self.protocol().await;
        protocol.connect().await?;
        Ok(protocol.instructions())
    }

    /// Uses only this protocol version, or negotiates again with `None`: `withProtocolVersion()`.
    ///
    /// # Errors
    ///
    /// Fails for a version this client doesn't support.
    pub async fn with_protocol_version(self, version: Option<ProtocolVersion>) -> laravel::Result<Self> {
        if let Some(version) = version
            && !ProtocolVersion::client_supported()
                .iter()
                .any(|supported| supported == version.value())
        {
            return Err(error::client(format!(
                "This client does not support protocol version [{}]. It supports [{}].",
                version.value(),
                ProtocolVersion::client_supported().join(", "),
            )));
        }
        self.protocol().await.pin_protocol_version(version).await;
        Ok(self)
    }

    /// The negotiated protocol version: `protocolVersion()`.
    ///
    /// # Errors
    ///
    /// Fails when the client can't connect.
    pub async fn protocol_version(&self) -> laravel::Result<ProtocolVersion> {
        let mut protocol = self.protocol().await;
        protocol.connect().await?;
        protocol.connection_protocol()
    }

    /// Pings the server: `ping()`.
    ///
    /// # Errors
    ///
    /// Fails when the server doesn't answer.
    pub async fn ping(&self) -> laravel::Result<()> {
        self.protocol()
            .await
            .dispatch(&Simple {
                method: "ping",
                params: Map::new(),
            })
            .await
            .map(|_| ())
    }

    /// The server's tools that the client offers, by name: `tools($limit, $default)`. With a
    /// `default`, an [authorization requirement](ClientError::AuthorizationRequired) returns it.
    ///
    /// # Errors
    ///
    /// Fails when the request fails.
    pub async fn tools(
        &self,
        limit: Option<i64>,
        default: Option<IndexMap<String, Tool>>,
    ) -> laravel::Result<IndexMap<String, Tool>> {
        let payloads = self.protocol().await;
        let payloads = authorized(fetch_with(payloads, "tools", limit).await, default.as_ref())?;
        let Some(payloads) = payloads else {
            return Ok(default.unwrap_or_default());
        };
        let mut tools = IndexMap::new();
        for payload in payloads {
            match Tool::parse(Some(self.clone()), &payload) {
                Ok(tool) => {
                    tools.insert(tool.name.clone(), tool);
                }
                Err(primitives::InvalidTool::Mirrored(exception)) => {
                    let name = payload.get("name").and_then(Value::as_str).unwrap_or("unknown");
                    tracing::warn!(target: "laravel_mcp", "Excluded the MCP tool [{name}] from the tool list because {exception}.");
                }
                Err(primitives::InvalidTool::Payload) => {
                    return Err(error::client("Invalid tool payload from server."));
                }
            }
        }
        tools.retain(|name, _| self.allows_tool(name));
        Ok(tools)
    }

    /// Calls a tool by its name or listing: `callTool($tool, $arguments)`.
    ///
    /// # Errors
    ///
    /// Fails when the client hides the tool, or the call fails.
    pub async fn call_tool(&self, tool: impl Into<ToolRef>, arguments: Object) -> laravel::Result<ToolResult> {
        let (name, mirrored) = match tool.into() {
            ToolRef::Name(name) => (name, None),
            ToolRef::Tool(tool) => (tool.name.clone(), Some(tool.mirrored_parameters().clone())),
        };
        if !self.allows_tool(&name) {
            return Err(error::client(format!(
                "MCP tool [{name}] is not allowed on this client."
            )));
        }
        let call = CallTool {
            name: name.clone(),
            arguments: arguments.clone(),
            mirrored_parameters: mirrored.clone(),
        };
        let result = self.protocol().await.dispatch(&call).await;
        match result {
            Ok(result) => ToolResult::from(&result),
            Err(error) => {
                let Some(exception) = error.downcast_ref::<JsonRpcException>() else {
                    return Err(error);
                };
                if exception.code() != ErrorCode::HeaderMismatch.value() {
                    return Err(error);
                }
                let refreshed = self
                    .tools(None, None)
                    .await?
                    .get(&name)
                    .map(|tool| tool.mirrored_parameters().clone());
                let Some(refreshed) = refreshed else {
                    return Err(error);
                };
                let previous = match &mirrored {
                    Some(mirrored) => mirrored.headers(&arguments).unwrap_or_default(),
                    None => Vec::new(),
                };
                if refreshed.headers(&arguments).unwrap_or_default() == previous {
                    return Err(error);
                }
                let call = CallTool {
                    name,
                    arguments,
                    mirrored_parameters: Some(refreshed),
                };
                ToolResult::from(&self.protocol().await.dispatch(&call).await?)
            }
        }
    }

    /// The server's prompts, by name: `prompts($limit, $default)`.
    ///
    /// # Errors
    ///
    /// Fails when the request fails.
    pub async fn prompts(
        &self,
        limit: Option<i64>,
        default: Option<IndexMap<String, Prompt>>,
    ) -> laravel::Result<IndexMap<String, Prompt>> {
        let payloads = authorized(
            fetch_with(self.protocol().await, "prompts", limit).await,
            default.as_ref(),
        )?;
        let Some(payloads) = payloads else {
            return Ok(default.unwrap_or_default());
        };
        let mut prompts = IndexMap::new();
        for payload in payloads {
            let prompt = Prompt::from(&payload)?;
            prompts.insert(prompt.name.clone(), prompt);
        }
        Ok(prompts)
    }

    /// A prompt with arguments: `getPrompt($name, $arguments)`.
    ///
    /// # Errors
    ///
    /// Fails when the request fails.
    pub async fn get_prompt(&self, name: &str, arguments: Object) -> laravel::Result<PromptResult> {
        let mut params = Map::new();
        params.insert("name".into(), json!(name));
        params.insert("arguments".into(), Value::Object(arguments));
        PromptResult::from(
            &self
                .protocol()
                .await
                .dispatch(&Simple {
                    method: "prompts/get",
                    params,
                })
                .await?,
        )
    }

    /// The server's resources, by URI: `resources($limit, $default)`.
    ///
    /// # Errors
    ///
    /// Fails when the request fails.
    pub async fn resources(
        &self,
        limit: Option<i64>,
        default: Option<IndexMap<String, Resource>>,
    ) -> laravel::Result<IndexMap<String, Resource>> {
        let payloads = authorized(
            fetch_with(self.protocol().await, "resources", limit).await,
            default.as_ref(),
        )?;
        let Some(payloads) = payloads else {
            return Ok(default.unwrap_or_default());
        };
        let mut resources = IndexMap::new();
        for payload in payloads {
            let resource = Resource::from(&payload)?;
            resources.insert(resource.uri.clone(), resource);
        }
        Ok(resources)
    }

    /// Reads a resource: `readResource($uri)`.
    ///
    /// # Errors
    ///
    /// Fails when the request fails.
    pub async fn read_resource(&self, uri: &str) -> laravel::Result<ResourceReadResult> {
        let mut params = Map::new();
        params.insert("uri".into(), json!(uri));
        ResourceReadResult::from(
            &self
                .protocol()
                .await
                .dispatch(&Simple {
                    method: "resources/read",
                    params,
                })
                .await?,
        )
    }

    /// What it takes to rebuild the client, as a queued job does: `__serialize()`. A named client
    /// is rebuilt from its name.
    pub async fn recipe(&self) -> Value {
        let settings = self.settings();
        if let Some(name) = settings.name {
            return json!({ "name": name });
        }
        let protocol = self.protocol().await;
        json!({
            "name": null,
            "clientInfo": self.inner.client_info.to_value(),
            "transport": protocol.transport.recipe(),
            "protocolVersion": protocol.pinned_protocol_version().map(ProtocolVersion::value),
            "cache": protocol.cache().map(|cache| json!({ "store": cache.store, "for": cache.for_ })),
            "onlyTools": settings.only_tools,
            "exceptTools": settings.except_tools,
        })
    }

    /// Rebuilds a client from its [`recipe`](Self::recipe): `__unserialize()`.
    ///
    /// # Errors
    ///
    /// Fails for an unknown name or a malformed recipe.
    pub async fn from_recipe(recipe: &Value) -> laravel::Result<Self> {
        if let Some(name) = recipe.get("name").and_then(Value::as_str) {
            return manager::build(name).await;
        }
        let transport = recipe
            .get("transport")
            .and_then(Value::as_object)
            .ok_or_else(|| error::client("Unable to rebuild transport from an unknown recipe."))?;
        let pinned = recipe
            .get("protocolVersion")
            .and_then(Value::as_str)
            .and_then(ProtocolVersion::try_from_str);
        let client_info = recipe.get("clientInfo").and_then(Implementation::from_value);
        let mut client = Self::from_boxed(transport::from_recipe(transport)?, client_info, pinned);
        if let Some(cache) = recipe.get("cache").filter(|cache| cache.is_object()) {
            let text = |key: &str| cache.get(key).and_then(Value::as_str).map(str::to_owned);
            client = client.with_cache(text("store"), text("for"));
        }
        if let Some(Value::Array(only)) = recipe.get("onlyTools") {
            client = client.only_tools(only.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(Value::Array(except)) = recipe.get("exceptTools") {
            client = client.except_tools(except.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        Ok(client)
    }
}

async fn fetch_with(
    mut protocol: tokio::sync::MutexGuard<'_, Protocol>,
    kind: &'static str,
    limit: Option<i64>,
) -> laravel::Result<Vec<Object>> {
    fetch_list(&mut protocol, kind, limit).await
}

/// `catch (AuthorizationRequiredException)`: `None` to return the default instead.
fn authorized<T, D>(result: laravel::Result<T>, default: Option<&D>) -> laravel::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if default.is_some() && matches!(error::of(&error), Some(ClientError::AuthorizationRequired { .. })) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A tool by its name, or as listed: `Tool|string`.
#[derive(Debug, Clone)]
pub enum ToolRef {
    /// A name.
    Name(String),
    /// A listed tool, with its mirrored parameters.
    Tool(Box<Tool>),
}

impl From<&str> for ToolRef {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

impl From<String> for ToolRef {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

impl From<&Tool> for ToolRef {
    fn from(tool: &Tool) -> Self {
        Self::Tool(Box::new(tool.clone()))
    }
}

impl From<Tool> for ToolRef {
    fn from(tool: Tool) -> Self {
        Self::Tool(Box::new(tool))
    }
}

/// A client of a server behind a URL, with tokens, headers and OAuth: `Laravel\Mcp\WebClient`.
/// It dereferences to its [`Client`].
#[derive(Clone, Debug)]
pub struct WebClient {
    client: Client,
    oauth: Option<OAuthConfig>,
}

impl std::ops::Deref for WebClient {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

impl From<WebClient> for Client {
    fn from(web: WebClient) -> Self {
        web.client
    }
}

macro_rules! delegate {
    ($($(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(
            $(#[$meta])*
            #[must_use]
            pub fn $name(self, $($arg: $ty),*) -> Self {
                Self { client: self.client.$name($($arg),*), oauth: self.oauth }
            }
        )*
    };
}

impl WebClient {
    delegate! {
        /// See [`Client::with_cache`].
        with_cache(store: Option<String>, for_: Option<String>);
        /// See [`Client::without_cache`].
        without_cache();
        /// See [`Client::with_timeout`].
        with_timeout(seconds: f64);
    }

    /// See [`Client::only_tools`].
    #[must_use]
    pub fn only_tools<S: Into<String>>(self, tools: impl IntoIterator<Item = S>) -> Self {
        Self {
            client: self.client.only_tools(tools),
            oauth: self.oauth,
        }
    }

    /// See [`Client::except_tools`].
    #[must_use]
    pub fn except_tools<S: Into<String>>(self, tools: impl IntoIterator<Item = S>) -> Self {
        Self {
            client: self.client.except_tools(tools),
            oauth: self.oauth,
        }
    }

    /// See [`Client::with_protocol_version`].
    ///
    /// # Errors
    ///
    /// Fails for a version this client doesn't support.
    pub async fn with_protocol_version(self, version: Option<ProtocolVersion>) -> laravel::Result<Self> {
        Ok(Self {
            client: self.client.with_protocol_version(version).await?,
            oauth: self.oauth,
        })
    }

    pub(crate) fn set_name(self, name: Option<String>) -> Self {
        Self {
            client: self.client.set_name(name),
            oauth: self.oauth,
        }
    }

    /// The client, without the web client's methods.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Sends a bearer token, fixed or read on every request: `withToken($token)`.
    #[must_use]
    pub fn with_token(self, token: impl Into<Token>) -> Self {
        let token = token.into();
        self.client.configure(move |protocol| {
            if let Some(http) = protocol.transport.as_http() {
                http.with_token(token);
            }
        });
        self
    }

    /// Adds headers to every request: `withHeaders($headers)`.
    #[must_use]
    pub fn with_headers<K: Into<String>, V: Into<String>>(self, headers: impl IntoIterator<Item = (K, V)>) -> Self {
        let headers: Vec<(String, String)> = headers
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        self.client.configure(move |protocol| {
            if let Some(http) = protocol.transport.as_http() {
                http.with_headers(headers);
            }
        });
        self
    }

    /// Authorizes with OAuth: `withOAuth($clientId, $clientSecret, $scope, $redirectUri)`.
    #[must_use]
    pub fn with_oauth(
        mut self,
        client_id: Option<String>,
        client_secret: Option<String>,
        scope: Option<String>,
        redirect_uri: Option<String>,
    ) -> Self {
        self.oauth = Some(OAuthConfig {
            client_id,
            client_secret,
            scope,
            redirect_uri,
        });
        self
    }

    /// The OAuth flow for the server: `oAuthClient($resourceMetadataUrl, $challengeScope)`.
    ///
    /// # Errors
    ///
    /// Fails without [`with_oauth`](Self::with_oauth).
    pub async fn oauth_client(
        &self,
        resource_metadata_url: Option<String>,
        challenge_scope: Option<String>,
    ) -> laravel::Result<OAuthClient> {
        let Some(config) = &self.oauth else {
            return Err(error::oauth(
                "No OAuth configuration found. Call withOAuth() before oAuthClient().",
            ));
        };
        let mut config = config.clone();
        let name = self.client.name();
        if let Some(name) = &name
            && config.redirect_uri.is_none()
        {
            config.redirect_uri = oauth::routes::url(&format!("mcp.oauth.{name}.callback"));
        }
        let (url, headers) = {
            let mut protocol = self.client.protocol().await;
            let http = protocol
                .transport
                .as_http()
                .ok_or_else(|| error::oauth("The client isn't a web client."))?;
            (http.url().to_owned(), http.custom_headers().to_vec())
        };
        Ok(OAuthClient::new(
            config,
            url,
            resource_metadata_url,
            challenge_scope,
            name.and_then(|name| oauth::routes::url(&format!("mcp.oauth.{name}.client-metadata"))),
            headers,
        ))
    }
}
