//! The `mcp` configuration section.

use laravel::config::Section;

/// Laravel MCP's settings. Laravel MCP's PHP `config/mcp.php` has no environment variables for
/// these settings; the port reads them from the `MCP_*` variables below, with the same defaults.
///
/// Override them in `src/app.rs`:
///
/// ```no_run
/// use laravel_mcp::McpConfig;
///
/// laravel::Application::configure().with_config(|config, _| {
///     config.section_mut::<McpConfig>().allowed_origins = vec!["https://app.example.com".into()];
/// });
/// ```
#[derive(Debug, Clone, PartialEq, Section)]
pub struct McpConfig {
    /// Origins that may call web servers besides the application's own URL and loopback hosts.
    /// `*` allows every origin (`mcp.allowed_origins`).
    #[env("MCP_ALLOWED_ORIGINS", separator = ",")]
    pub allowed_origins: Vec<String>,
    /// How many tools one `execute_tools` call may run (`mcp.tool_search.max_tool_calls`).
    #[env("MCP_TOOL_SEARCH_MAX_TOOL_CALLS", default = 10)]
    pub tool_search_max_tool_calls: usize,
    /// The most bytes a tool search or execution result may hold
    /// (`mcp.tool_search.max_output_bytes`).
    #[env("MCP_TOOL_SEARCH_MAX_OUTPUT_BYTES", default = 65_536)]
    pub tool_search_max_output_bytes: usize,
    /// The named clients (`mcp.clients`), by name.
    pub clients: indexmap::IndexMap<String, crate::client::ClientConfig>,
}

/// The application's MCP settings, or the defaults outside an application.
pub(crate) fn current() -> McpConfig {
    if laravel::context::Context::current().is_none() {
        return McpConfig {
            allowed_origins: Vec::new(),
            tool_search_max_tool_calls: 10,
            tool_search_max_output_bytes: 65_536,
            clients: indexmap::IndexMap::new(),
        };
    }

    laravel::config()
        .get::<McpConfig>()
        .cloned()
        .unwrap_or_else(|| McpConfig {
            allowed_origins: Vec::new(),
            tool_search_max_tool_calls: 10,
            tool_search_max_output_bytes: 65_536,
            clients: indexmap::IndexMap::new(),
        })
}

/// Whether the application runs in debug mode.
pub(crate) fn debug() -> bool {
    laravel::context::Context::current().is_some() && laravel::config().app.debug
}
