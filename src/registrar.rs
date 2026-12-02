//! Registering servers: web servers on HTTP routes, and local servers that `mcp:start` runs on
//! stdio.

use std::sync::Arc;

use indexmap::IndexMap;
use laravel::http::{IntoMiddleware, MiddlewareGroup};
use laravel::routing::{Route, Router};

use crate::middleware::{AddWwwAuthenticateHeader, ReorderJsonAccept, ValidateMcpHeaders, ValidateOrigin};
use crate::server::Server;

/// A server on an HTTP route.
#[derive(Clone)]
pub struct WebServer {
    uri: String,
    server: Arc<dyn Server>,
    middleware: MiddlewareGroup,
}

impl std::fmt::Debug for WebServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebServer")
            .field("uri", &self.uri)
            .finish_non_exhaustive()
    }
}

impl WebServer {
    /// Add middleware to the server's route, such as an authentication guard. It runs after the
    /// route's MCP middleware, so `AddWwwAuthenticateHeader` answers its `401`s with a challenge.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.middleware = std::mem::take(&mut self.middleware).with(middleware);
        self
    }

    /// The route's URI, such as `/mcp/weather`.
    #[must_use]
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// The route's parameters, such as `team` for `/mcp/{team}`.
    #[must_use]
    pub fn parameter_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut rest = self.uri.as_str();
        while let Some(start) = rest.find('{') {
            let Some(end) = rest[start..].find('}') else {
                break;
            };
            let name = rest[start + 1..start + end]
                .trim_start_matches('*')
                .trim_end_matches('?')
                .split(':')
                .next()
                .unwrap_or_default();
            names.push(name.to_owned());
            rest = &rest[start + end + 1..];
        }
        names
    }

    /// The server.
    #[must_use]
    pub fn server(&self) -> Arc<dyn Server> {
        Arc::clone(&self.server)
    }

    /// Register the server's routes: `POST` runs the server, and `GET` and `DELETE` answer with
    /// `405`, as the streamable HTTP transport allows for servers without streams or sessions.
    pub fn register(&self, route: &mut Router) {
        route
            .get(&self.uri, crate::middleware::method_not_allowed)
            .middleware(ValidateOrigin);
        route
            .delete(&self.uri, crate::middleware::method_not_allowed)
            .middleware(ValidateOrigin);

        let server = Arc::clone(&self.server);
        let handler = move |request: laravel::axum::extract::Request| {
            let server = Arc::clone(&server);
            async move { crate::transport::serve(server, request).await }
        };

        let route: &mut Route = route.post(&self.uri, handler);
        route
            .middleware((
                ValidateOrigin,
                ReorderJsonAccept,
                ValidateMcpHeaders,
                AddWwwAuthenticateHeader,
            ))
            .middleware(self.middleware.clone());
    }
}

/// The servers an application registers, as Laravel MCP's `Mcp` facade keeps them. Register
/// them in the closure you give [`McpServiceProvider::routes`](crate::McpServiceProvider::routes),
/// the counterpart of `routes/ai.php`.
#[derive(Clone, Default)]
pub struct Mcp {
    local: IndexMap<String, Arc<dyn Server>>,
    web: IndexMap<String, WebServer>,
    clients: IndexMap<String, crate::client::manager::Factory>,
    oauth: IndexMap<String, crate::client::oauth::OAuthRoutes>,
}

impl std::fmt::Debug for Mcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mcp")
            .field("local", &self.local.keys().collect::<Vec<_>>())
            .field("web", &self.web.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A registered server: local or web.
#[derive(Debug, Clone)]
pub enum RegisteredServer {
    /// A local server, by handle.
    Local(String),
    /// A web server.
    Web(WebServer),
}

impl Mcp {
    /// Serve a server over the streamable HTTP transport at a URI, such as `/mcp/weather`.
    pub fn web(&mut self, uri: &str, server: impl Server) -> &mut WebServer {
        let uri = if uri.starts_with('/') {
            uri.to_owned()
        } else {
            format!("/{uri}")
        };
        let key = uri.trim_start_matches('/').to_owned();

        self.web.insert(
            key.clone(),
            WebServer {
                uri,
                server: Arc::new(server),
                middleware: MiddlewareGroup::new(),
            },
        );

        self.web.get_mut(&key).expect("the server was just added")
    }

    /// Make a server available to `mcp:start <handle>`, which runs it on stdio.
    pub fn local(&mut self, handle: &str, server: impl Server) -> &mut Self {
        self.local.insert(handle.to_owned(), Arc::new(server));
        self
    }

    /// The local server with a handle.
    #[must_use]
    pub fn get_local_server(&self, handle: &str) -> Option<Arc<dyn Server>> {
        self.local.get(handle).cloned()
    }

    /// The web server at a URI, with or without its leading slash.
    #[must_use]
    pub fn get_web_server(&self, uri: &str) -> Option<&WebServer> {
        self.web.get(uri.trim_start_matches('/'))
    }

    /// Every server, local servers first, by handle or URI without its leading slash.
    #[must_use]
    pub fn servers(&self) -> Vec<(String, RegisteredServer)> {
        self.local
            .keys()
            .map(|handle| (handle.clone(), RegisteredServer::Local(handle.clone())))
            .chain(
                self.web
                    .iter()
                    .map(|(uri, server)| (uri.clone(), RegisteredServer::Web(server.clone()))),
            )
            .collect()
    }

    /// The web servers.
    pub fn web_servers(&self) -> impl Iterator<Item = &WebServer> {
        self.web.values()
    }

    /// Registers a named client, built on first use: `Mcp::registerClient($name, $factory)`.
    pub fn register_client<C: Into<crate::client::manager::AnyClient>>(
        &mut self,
        name: &str,
        factory: impl Fn() -> C + Send + Sync + 'static,
    ) -> &mut Self {
        self.clients.insert(name.to_owned(), Arc::new(move || factory().into()));
        self
    }

    /// The registered client factories.
    pub(crate) fn client_factories(&self) -> impl Iterator<Item = (&String, &crate::client::manager::Factory)> {
        self.clients.iter()
    }

    /// Registers the OAuth routes of a named web client: `GET /mcp/{client}/connect` sends the
    /// user to the authorization server, `GET /mcp/oauth/{client}/callback` exchanges the code and
    /// calls `handler`, and `GET /mcp/oauth/{client}/client-metadata.json` serves the client ID
    /// metadata document: `Mcp::oAuthRoutesFor($client, $handler)`.
    ///
    /// The handler stores the tokens. Without a response of its own, the user goes back to where
    /// they came from, or to `/`.
    pub fn oauth_routes_for<F, Fut>(&mut self, client: &str, handler: F) -> &mut crate::client::oauth::OAuthRoutes
    where
        F: Fn(crate::client::oauth::OAuthCallback) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<Option<laravel::http::Response>>> + Send + 'static,
    {
        self.oauth.insert(
            client.to_owned(),
            crate::client::oauth::OAuthRoutes::new(client, handler),
        );
        self.oauth.get_mut(client).expect("the routes were just added")
    }

    /// The OAuth routes.
    pub(crate) fn oauth_routes(&self) -> impl Iterator<Item = &crate::client::oauth::OAuthRoutes> {
        self.oauth.values()
    }
}

/// Register a server on a route of your own route file, outside the [`Mcp`] registry. The
/// `mcp:inspector` command doesn't know such servers.
pub fn web_route(route: &mut Router, uri: &str, server: impl Server) -> WebServer {
    let mut registry = Mcp::default();
    let web = registry.web(uri, server).clone();
    web.register(route);
    web
}
