//! Named clients: `Laravel\Mcp\Client\ClientManager` and the `mcp.clients` configuration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::error;
use super::{Client, WebClient};
use crate::enums::ProtocolVersion;

/// A client from a factory or the configuration: a [`Client`] or a [`WebClient`].
#[derive(Clone, Debug)]
pub enum AnyClient {
    /// A client without the web client's methods.
    Client(Client),
    /// A web client.
    Web(WebClient),
}

impl AnyClient {
    /// The client.
    #[must_use]
    pub fn client(&self) -> &Client {
        match self {
            Self::Client(client) => client,
            Self::Web(web) => web.client(),
        }
    }

    fn named(self, name: &str) -> Self {
        match self {
            Self::Client(client) => Self::Client(client.set_name(Some(name.to_owned()))),
            Self::Web(web) => Self::Web(web.set_name(Some(name.to_owned()))),
        }
    }
}

impl From<Client> for AnyClient {
    fn from(client: Client) -> Self {
        Self::Client(client)
    }
}

impl From<WebClient> for AnyClient {
    fn from(web: WebClient) -> Self {
        Self::Web(web)
    }
}

pub(crate) type Factory = Arc<dyn Fn() -> AnyClient + Send + Sync>;

/// A client in `mcp.clients`: its `url` or `command`, and options.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClientConfig {
    /// The server's URL, for a web client.
    pub url: Option<String>,
    /// A bearer token.
    pub token: Option<String>,
    /// Headers sent with every request.
    pub headers: Vec<(String, String)>,
    /// OAuth settings.
    pub oauth: Option<OAuthClientConfig>,
    /// The command that runs the server, for a local client.
    pub command: Option<String>,
    /// The command's arguments.
    pub args: Vec<String>,
    /// The command's environment.
    pub env: Vec<(String, String)>,
    /// How long to wait for the server, in seconds.
    pub timeout: Option<f64>,
    /// Caching: `Some` caches, with an optional store and owner.
    pub cache: Option<CacheConfig>,
    /// A protocol version to use instead of negotiating.
    pub protocol_version: Option<String>,
    /// The tools to offer (`tools.only`).
    pub only_tools: Option<Vec<String>>,
    /// The tools to hide (`tools.except`).
    pub except_tools: Vec<String>,
}

/// `mcp.clients.*.oauth`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OAuthClientConfig {
    /// `client_id`.
    pub client_id: Option<String>,
    /// `client_secret`.
    pub client_secret: Option<String>,
    /// `scope`.
    pub scope: Option<String>,
    /// `redirect_uri`.
    pub redirect_uri: Option<String>,
}

/// `mcp.clients.*.cache`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheConfig {
    /// The store.
    pub store: Option<String>,
    /// Whose private results these are.
    pub for_: Option<String>,
}

impl ClientConfig {
    /// A web client of `url`.
    pub fn web(url: impl Into<String>) -> Self {
        Self {
            url: Some(url.into()),
            ..Self::default()
        }
    }

    /// A local client running `command`.
    pub fn local<S: Into<String>>(command: impl Into<String>, args: impl IntoIterator<Item = S>) -> Self {
        Self {
            command: Some(command.into()),
            args: args.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// `token`.
    #[must_use]
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// `headers`.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// `env`.
    #[must_use]
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// `timeout`.
    #[must_use]
    pub const fn timeout(mut self, seconds: f64) -> Self {
        self.timeout = Some(seconds);
        self
    }

    /// `oauth`.
    #[must_use]
    pub fn oauth(mut self, oauth: OAuthClientConfig) -> Self {
        self.oauth = Some(oauth);
        self
    }

    /// `cache`.
    #[must_use]
    pub fn cache(mut self, store: Option<String>, for_: Option<String>) -> Self {
        self.cache = Some(CacheConfig { store, for_ });
        self
    }

    /// `protocol_version`.
    #[must_use]
    pub fn protocol_version(mut self, version: impl Into<String>) -> Self {
        self.protocol_version = Some(version.into());
        self
    }

    /// `tools.only`.
    #[must_use]
    pub fn only_tools<S: Into<String>>(mut self, tools: impl IntoIterator<Item = S>) -> Self {
        self.only_tools = Some(tools.into_iter().map(Into::into).collect());
        self
    }

    /// `tools.except`.
    #[must_use]
    pub fn except_tools<S: Into<String>>(mut self, tools: impl IntoIterator<Item = S>) -> Self {
        self.except_tools = tools.into_iter().map(Into::into).collect();
        self
    }
}

fn filled(value: Option<&String>) -> Option<&String> {
    value.filter(|value| !value.trim().is_empty())
}

/// The named clients, built once and shared: `ClientManager`.
#[derive(Default)]
pub struct ClientManager {
    factories: Mutex<HashMap<String, Factory>>,
    clients: Mutex<HashMap<String, AnyClient>>,
}

impl ClientManager {
    /// Registers a client factory, replacing a client built before: `registerClient($name, $factory)`.
    pub async fn register_client(&self, name: &str, factory: impl Fn() -> AnyClient + Send + Sync + 'static) {
        let previous = self.clients.lock().expect("the MCP clients").remove(name);
        if let Some(previous) = previous {
            previous.client().disconnect().await;
        }
        self.factories
            .lock()
            .expect("the MCP clients")
            .insert(name.to_owned(), Arc::new(factory));
    }

    pub(crate) fn register_factory(&self, name: &str, factory: Factory) {
        self.factories
            .lock()
            .expect("the MCP clients")
            .insert(name.to_owned(), factory);
    }

    /// The named client, built on first use: `client($name)`.
    ///
    /// # Errors
    ///
    /// Fails for a name that's neither registered nor configured.
    pub async fn client(&self, name: &str) -> laravel::Result<AnyClient> {
        if let Some(client) = self.clients.lock().expect("the MCP clients").get(name) {
            return Ok(client.clone());
        }
        let client = self.build(name).await?;
        Ok(self
            .clients
            .lock()
            .expect("the MCP clients")
            .entry(name.to_owned())
            .or_insert(client)
            .clone())
    }

    /// A new client by its name: `build($name)`.
    ///
    /// # Errors
    ///
    /// Fails for a name that's neither registered nor configured.
    pub async fn build(&self, name: &str) -> laravel::Result<AnyClient> {
        let factory = self.factories.lock().expect("the MCP clients").get(name).cloned();
        let client = match factory {
            Some(factory) => factory(),
            None => {
                let config = crate::config::current().clients.get(name).cloned();
                match config {
                    Some(config) => from_config(name, &config).await?,
                    None => return Err(error::client(format!("MCP client [{name}] has not been registered."))),
                }
            }
        };
        Ok(client.named(name))
    }

    /// Disconnects every client built: `disconnectAll()`.
    pub async fn disconnect_all(&self) {
        let clients: Vec<AnyClient> = self
            .clients
            .lock()
            .expect("the MCP clients")
            .drain()
            .map(|(_, client)| client)
            .collect();
        for client in clients {
            client.client().disconnect().await;
        }
    }
}

/// `fromConfig($name)`.
async fn from_config(name: &str, config: &ClientConfig) -> laravel::Result<AnyClient> {
    let mut client: AnyClient = if let Some(url) = filled(config.url.as_ref()) {
        let mut web = Client::web(url.clone()).with_headers(
            config
                .headers
                .iter()
                .filter(|(_, value)| !value.trim().is_empty())
                .cloned(),
        );
        if let Some(token) = filled(config.token.as_ref()) {
            web = web.with_token(token.clone());
        }
        if let Some(oauth) = &config.oauth {
            web = web.with_oauth(
                oauth.client_id.clone(),
                oauth.client_secret.clone(),
                oauth.scope.clone(),
                oauth.redirect_uri.clone(),
            );
        }
        web.into()
    } else if let Some(command) = filled(config.command.as_ref()) {
        Client::local(
            command.clone(),
            config.args.clone(),
            config.env.iter().filter(|(_, value)| !value.trim().is_empty()).cloned(),
        )
        .into()
    } else {
        return Err(error::client(format!(
            "MCP client [{name}] must define a [url] or [command]."
        )));
    };
    let configure = |client: Client| -> Client {
        let mut client = client;
        if let Some(timeout) = config.timeout {
            client = client.with_timeout(timeout);
        }
        if let Some(cache) = &config.cache {
            client = client.with_cache(cache.store.clone(), cache.for_.clone());
        }
        if let Some(only) = &config.only_tools {
            client = client.only_tools(only.clone());
        }
        client.except_tools(config.except_tools.clone())
    };
    client = match client {
        AnyClient::Client(inner) => AnyClient::Client(configure(inner)),
        AnyClient::Web(web) => {
            let oauth = web.oauth.clone();
            AnyClient::Web(WebClient {
                client: configure(web.client),
                oauth,
            })
        }
    };
    if let Some(version) = filled(config.protocol_version.as_ref()) {
        let version = ProtocolVersion::try_from_str(version).ok_or_else(|| {
            error::client(format!(
                "\"{version}\" is not a valid backing value for enum ProtocolVersion"
            ))
        })?;
        client = match client {
            AnyClient::Client(inner) => AnyClient::Client(inner.with_protocol_version(Some(version)).await?),
            AnyClient::Web(web) => AnyClient::Web(web.with_protocol_version(Some(version)).await?),
        };
    }
    Ok(client)
}

/// The named client of the application: `Mcp::client($name)`.
///
/// # Errors
///
/// Fails outside an application with Laravel MCP, or for an unknown name.
pub async fn client(name: &str) -> laravel::Result<AnyClient> {
    laravel::container::resolve::<ClientManager>().await?.client(name).await
}

pub(crate) async fn build(name: &str) -> laravel::Result<Client> {
    Ok(laravel::container::resolve::<ClientManager>()
        .await?
        .build(name)
        .await?
        .client()
        .clone())
}
