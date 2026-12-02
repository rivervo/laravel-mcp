//! The connect, callback and client metadata routes of a web client: `OAuthRouteRegistrar`.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use futures_util::future::BoxFuture;
use laravel::http::{IntoMiddleware, IntoResponse, MiddlewareGroup, Redirect, Request, Response};
use laravel::routing::Router;
use serde_json::{Map, Value, json};

use super::super::error;
use super::TokenSet;
use crate::client::manager::AnyClient;

static URIS: RwLock<Option<HashMap<String, String>>> = RwLock::new(None);

fn remember(name: String, uri: String) {
    URIS.write()
        .expect("the OAuth routes")
        .get_or_insert_with(HashMap::new)
        .insert(name, uri);
}

/// The URL of a named OAuth route, such as `mcp.oauth.github.callback`: `OAuthRouteRegistrar::url()`.
/// `APP_URL` comes first when it's set. `None` for a route that isn't registered.
#[must_use]
pub fn url(name: &str) -> Option<String> {
    let uri = URIS.read().expect("the OAuth routes").as_ref()?.get(name)?.clone();
    if laravel::context::Context::current().is_none() {
        return Some(uri);
    }
    let root = laravel::config().app.url.trim_end_matches('/').to_owned();
    Some(if root.is_empty() {
        laravel::url::to(&uri)
    } else {
        format!("{root}{uri}")
    })
}

/// What the callback route hands your handler: the client's name, the tokens and where the user
/// was going.
#[derive(Debug)]
pub struct OAuthCallback {
    /// The client's name.
    pub client: String,
    /// The tokens.
    pub token: TokenSet,
    /// Where the user goes next, from the connect route.
    pub return_to: Option<String>,
    /// The callback's request.
    pub request: Request,
}

type Handler = Arc<dyn Fn(OAuthCallback) -> BoxFuture<'static, laravel::Result<Option<Response>>> + Send + Sync>;

/// The OAuth routes of a web client, registered with [`Mcp::oauth_routes_for`](crate::Mcp::oauth_routes_for).
#[derive(Clone)]
pub struct OAuthRoutes {
    client: String,
    handler: Handler,
    web: bool,
    middleware: MiddlewareGroup,
    connect_uri: String,
    callback_uri: String,
    client_metadata_uri: String,
    client_metadata: Map<String, Value>,
}

impl std::fmt::Debug for OAuthRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthRoutes")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

fn slashed(uri: &str) -> String {
    if uri.starts_with('/') {
        uri.to_owned()
    } else {
        format!("/{uri}")
    }
}

impl OAuthRoutes {
    pub(crate) fn new<F, Fut>(client: &str, handler: F) -> Self
    where
        F: Fn(OAuthCallback) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<Option<Response>>> + Send + 'static,
    {
        let routes = Self {
            client: client.to_owned(),
            handler: Arc::new(move |callback| Box::pin(handler(callback))),
            web: true,
            middleware: MiddlewareGroup::new(),
            connect_uri: format!("/mcp/{client}/connect"),
            callback_uri: format!("/mcp/oauth/{client}/callback"),
            client_metadata_uri: format!("/mcp/oauth/{client}/client-metadata.json"),
            client_metadata: Map::new(),
        };
        routes.remember();
        routes
    }

    fn remember(&self) {
        let client = &self.client;
        remember(format!("mcp.oauth.{client}.connect"), self.connect_uri.clone());
        remember(format!("mcp.oauth.{client}.callback"), self.callback_uri.clone());
        remember(
            format!("mcp.oauth.{client}.client-metadata"),
            self.client_metadata_uri.clone(),
        );
    }

    /// Adds middleware to the connect and callback routes.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.middleware = std::mem::take(&mut self.middleware).with(middleware);
        self
    }

    /// Leaves the connect and callback routes out of the `web` group. They need a session.
    pub fn without_web_group(&mut self) -> &mut Self {
        self.web = false;
        self
    }

    /// The connect route's URI: `$connectUri`.
    pub fn connect_uri(&mut self, uri: &str) -> &mut Self {
        self.connect_uri = slashed(uri);
        self.remember();
        self
    }

    /// The callback route's URI: `$callbackUri`.
    pub fn callback_uri(&mut self, uri: &str) -> &mut Self {
        self.callback_uri = slashed(uri);
        self.remember();
        self
    }

    /// The client metadata document's URI: `$clientMetadataUri`.
    pub fn client_metadata_uri(&mut self, uri: &str) -> &mut Self {
        self.client_metadata_uri = slashed(uri);
        self.remember();
        self
    }

    /// More members of the client metadata document: `$clientMetadata`.
    pub fn client_metadata(&mut self, metadata: Map<String, Value>) -> &mut Self {
        self.client_metadata = metadata;
        self
    }

    /// Registers the connect and callback routes, in the `web` group unless left out of it.
    pub(crate) fn register_session_routes(&self, route: &mut Router) {
        let client = self.client.clone();
        let connect = move |request: Request| {
            let client = client.clone();
            async move {
                let resource_metadata =
                    super::flow_query(&request, "resource_metadata").filter(|value| !value.is_empty());
                let scope = super::flow_query(&request, "scope").filter(|value| !value.is_empty());
                let mut oauth = web_client(&client)
                    .await?
                    .oauth_client(resource_metadata, scope)
                    .await?;
                Ok::<_, laravel::Error>(oauth.redirect(&request, None).await?.into_response())
            }
        };
        route
            .get(&self.connect_uri, connect)
            .middleware(self.middleware.clone());

        let client = self.client.clone();
        let handler = Arc::clone(&self.handler);
        let callback = move |request: Request| {
            let (client, handler) = (client.clone(), Arc::clone(&handler));
            async move {
                let mut oauth = web_client(&client).await?.oauth_client(None, None).await?;
                let token = oauth.exchange_callback(&request).await?;
                let return_to = oauth.return_to().map(str::to_owned);
                let result = handler(OAuthCallback {
                    client,
                    token,
                    return_to: return_to.clone(),
                    request,
                })
                .await?;
                Ok::<_, laravel::Error>(match result {
                    Some(response) => response,
                    None => Redirect::to(return_to.unwrap_or_else(|| "/".into())).into_response(),
                })
            }
        };
        route
            .get(&self.callback_uri, callback)
            .middleware(self.middleware.clone());
    }

    /// Registers the client metadata document's route, without a middleware group.
    pub(crate) fn register_metadata_route(&self, route: &mut Router) {
        let client = self.client.clone();
        let extra = self.client_metadata.clone();
        let document = move || {
            let (client, extra) = (client.clone(), extra.clone());
            async move {
                let app = laravel::config().app.clone();
                let mut document = Map::new();
                document.insert("client_name".into(), json!(format!("{} MCP Client", app.name).trim()));
                document.insert("client_uri".into(), json!(app.url.trim_end_matches('/')));
                document.insert("grant_types".into(), json!(["authorization_code", "refresh_token"]));
                document.insert("response_types".into(), json!(["code"]));
                for (key, value) in &extra {
                    if !["client_secret", "client_secret_expires_at", "registration_access_token"]
                        .contains(&key.as_str())
                    {
                        document.insert(key.clone(), value.clone());
                    }
                }
                document.insert(
                    "client_id".into(),
                    json!(url(&format!("mcp.oauth.{client}.client-metadata"))),
                );
                let mut redirect_uris: Vec<String> = url(&format!("mcp.oauth.{client}.callback")).into_iter().collect();
                if let Some(extra) = extra.get("redirect_uris") {
                    let more: Vec<String> = match extra {
                        Value::Array(items) => items
                            .iter()
                            .map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_owned))
                            .collect(),
                        Value::String(item) => vec![item.clone()],
                        _ => Vec::new(),
                    };
                    for uri in more {
                        if !redirect_uris.contains(&uri) {
                            redirect_uris.push(uri);
                        }
                    }
                }
                document.insert("redirect_uris".into(), json!(redirect_uris));
                document.insert("token_endpoint_auth_method".into(), json!("none"));
                laravel::http::Json(Value::Object(document))
                    .into_response()
                    .with_header("Cache-Control", "max-age=3600, public")
            }
        };
        route.get(&self.client_metadata_uri, document);
    }

    pub(crate) const fn in_web_group(&self) -> bool {
        self.web
    }
}

/// `webClient($name)`.
async fn web_client(name: &str) -> laravel::Result<crate::client::WebClient> {
    match crate::client::client(name).await? {
        AnyClient::Web(web) => Ok(web),
        AnyClient::Client(_) => Err(error::client(format!("MCP client [{name}] does not support OAuth."))),
    }
}
