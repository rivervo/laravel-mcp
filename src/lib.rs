//! Laravel MCP for Laravel Rust: build [Model Context Protocol](https://modelcontextprotocol.io)
//! servers that let AI clients use your application's tools, resources, and prompts.
//!
//! A community port of [Laravel MCP](https://github.com/laravel/mcp) v1.3.0, maintained by
//! Rivervo. It isn't an official Laravel package.
//!
//! ```no_run
//! use laravel_mcp::server::{Server, Tools};
//! use laravel_mcp::schema::{JsonSchema, Properties};
//! use laravel_mcp::{Mcp, McpServiceProvider, Reply, Request, Response, Tool};
//!
//! pub struct CurrentWeatherTool;
//!
//! impl Tool for CurrentWeatherTool {
//!     fn description(&self) -> String {
//!         "Fetches the current weather forecast for a specified location.".into()
//!     }
//!
//!     fn schema(&self, schema: &JsonSchema) -> Properties {
//!         vec![("location".into(), schema.string().description("The location.").required())]
//!     }
//!
//!     async fn handle(&self, request: Request) -> laravel::Result<Reply> {
//!         let location = request.string("location").unwrap_or_default();
//!
//!         Ok(Response::text(format!("It's sunny in {location}.")).into())
//!     }
//! }
//!
//! pub struct WeatherServer;
//!
//! impl Server for WeatherServer {
//!     fn name(&self) -> String {
//!         "Weather Server".into()
//!     }
//!
//!     fn tools(&self, tools: &mut Tools) {
//!         tools.add(CurrentWeatherTool);
//!     }
//! }
//!
//! fn ai(mcp: &mut Mcp) {
//!     mcp.web("/mcp/weather", WeatherServer);
//!     mcp.local("weather", WeatherServer);
//! }
//!
//! laravel::Application::configure().with_providers(|providers| {
//!     providers.add(McpServiceProvider::new().routes(ai));
//! });
//! ```

pub mod client;
pub mod commands;
mod config;
pub mod enums;
pub mod json_rpc;
pub mod middleware;
mod provider;
mod registrar;
mod request;
mod response;
pub mod schema;
pub mod server;
pub mod testing;
pub mod transport;

pub use self::config::McpConfig;
pub use self::enums::{CacheScope, ErrorCode, Extension, IconTheme, MetaKey, ProtocolVersion, RequestHeader, Role};
pub use self::json_rpc::{JsonRpcException, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
pub use self::provider::McpServiceProvider;
pub use self::registrar::{Mcp, RegisteredServer, WebServer, web_route};
pub use self::request::Request;
pub use self::response::{Content, Reply, ReplyStream, ResourceLink, Response, ResponseFactory};
pub use self::server::annotations::{ResourceAnnotations, ToolAnnotations};
pub use self::server::completions::CompletionResponse;
pub use self::server::uri_template::UriTemplate;
pub use self::server::{Argument, Cacheable, DirectorySkill, Prompt, Resource, Server, Skill, Tool};

/// MCP Apps: resources that render interactive HTML in the client.
pub mod ui {
    pub use crate::server::ui::*;
}

/// Content types of responses.
pub mod content {
    pub use crate::response::{Blob, InvalidContent, Media, Notification, Text};
}
