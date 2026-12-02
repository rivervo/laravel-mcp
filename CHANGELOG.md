# Changelog

## 0.2.0

- The MCP client: `Client::web` (streamable HTTP, with SSE, sessions, tokens and headers) and `Client::local` (stdio), version negotiation with `server/discover` and the `initialize` fallback, tools, prompts and resources with pagination, tool filters, the response cache, recipes, and named clients from `McpConfig::clients` or `Mcp::register_client`.
- The client's OAuth: protected resource and authorization server discovery with SSRF checks, client ID metadata documents, dynamic client registration, PKCE, the `authorization_code`, `client_credentials` and `refresh_token` grants, and `Mcp::oauth_routes_for`.
- Breaking: `McpConfig` no longer implements `Eq` (its clients hold timeouts in seconds as `f64`).

## 0.1.0

- Initial port of Laravel MCP v1.3.0: servers, tools, resources, resource templates, prompts, completions, skills, tool search, MCP Apps metadata, streamable HTTP and stdio transports, `mcp:start`, `mcp:inspector`, `make:mcp-*`, and testing helpers.
