//! The service provider.

use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

use crate::registrar::Mcp;

type Routes = Arc<dyn Fn(&mut Mcp) + Send + Sync>;

/// Registers Laravel MCP: the `mcp` configuration, the servers you register in
/// [`routes`](Self::routes), the `mcp:*` and `make:mcp-*` commands, and the `mcp::app.html`
/// layout of app views.
///
/// ```no_run
/// use laravel_mcp::{Mcp, McpServiceProvider};
/// # use laravel_mcp::server::Server;
/// # struct WeatherServer;
/// # impl Server for WeatherServer {}
///
/// fn ai(mcp: &mut Mcp) {
///     mcp.web("/mcp/weather", WeatherServer);
///     mcp.local("weather", WeatherServer);
/// }
///
/// laravel::Application::configure().with_providers(|providers| {
///     providers.add(McpServiceProvider::new().routes(ai));
/// });
/// ```
#[derive(Clone, Default)]
pub struct McpServiceProvider {
    routes: Option<Routes>,
}

impl McpServiceProvider {
    /// A provider without servers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register servers, as `routes/ai.php` does.
    #[must_use]
    pub fn routes(mut self, routes: impl Fn(&mut Mcp) + Send + Sync + 'static) -> Self {
        self.routes = Some(Arc::new(routes));
        self
    }

    /// The registered servers.
    #[must_use]
    pub fn registry(&self) -> Mcp {
        let mut registry = Mcp::default();
        if let Some(routes) = &self.routes {
            routes(&mut registry);
        }
        registry
    }
}

impl ServiceProvider for McpServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let registry = self.registry();

        let web: Vec<_> = registry.web_servers().cloned().collect();
        app.routing().routes(move |route| {
            for server in &web {
                server.register(route);
            }
        });

        app.views()
            .namespace("mcp", laravel::embed!("resources/views"))
            .share("mcp_sdk", crate::server::ui::MCP_SDK);

        let oauth: Vec<_> = registry.oauth_routes().cloned().collect();
        let (session, plain): (Vec<_>, Vec<_>) = oauth
            .into_iter()
            .partition(crate::client::oauth::OAuthRoutes::in_web_group);
        let metadata: Vec<_> = session.iter().chain(plain.iter()).cloned().collect();
        app.routing().web(move |route| {
            for routes in &session {
                routes.register_session_routes(route);
            }
        });
        app.routing().routes(move |route| {
            for routes in &plain {
                routes.register_session_routes(route);
            }
            for routes in &metadata {
                routes.register_metadata_route(route);
            }
        });

        let clients = crate::client::ClientManager::default();
        for (name, factory) in registry.client_factories() {
            clients.register_factory(name, factory.clone());
        }
        app.instance(clients);

        app.instance(registry);
        app.discover(env!("CARGO_CRATE_NAME"));
    }
}
