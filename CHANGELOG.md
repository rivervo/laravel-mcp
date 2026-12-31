# Changelog

## Unreleased

- `Tools::len` and `Tools::is_empty`, so a test can check that `tools/list` leaves none of a server's tools out.

## 0.7.0 — 2026-12-30

- Requires laravel-rust 0.7 (`laravel-rust = "0.7"`). The crate uses none of the APIs 0.6 and 0.7 changed, so its code doesn't change. Applications on laravel-rust 0.5 keep using 0.6.x. Support for laravel-rust 0.7 by @jfatr (#6). Applications follow the [laravel-rust upgrade guide](https://github.com/laravel/rust-framework/blob/v0.7.0/docs/upgrade.md).

## 0.6.0 — 2026-12-24

- Requires laravel-rust 0.5 (`laravel-rust = "0.5"`). The crate uses none of the APIs 0.5 changed (job dispatch results, `retry_on_lost_connection`, `config::app::App`), so its code doesn't change. Applications on laravel-rust 0.4 keep using 0.5.x. Support for laravel-rust 0.5 by @tpharaoh (#5). Applications follow the [laravel-rust upgrade guide](https://github.com/laravel/rust-framework/blob/v0.5.0/docs/upgrade.md).

## 0.5.0 — 2026-12-17

- Requires laravel-rust 0.4 (`laravel-rust = "0.4"`). The library uses none of the APIs 0.4 changed, so its code doesn't change; the tests' request guard takes `&mut Request`, as `RequestGuard::user` now does. Support for laravel-rust 0.4 by @MElkmeshi (#4). Applications follow the [laravel-rust upgrade guide](https://github.com/laravel/rust-framework/blob/v0.4.0/docs/upgrade.md).
- Dependencies: tokio 1.54.2, indexmap 2.15 (lockfile).

## 0.4.0 — 2026-12-09

- Requires laravel-rust 0.3 (`laravel-rust = "0.3"`; unified database API without sqlx, CSRF mismatches answered with 403). The crate uses none of the changed APIs, so nothing else changes for it; applications follow the [laravel-rust upgrade guide](https://github.com/laravel/rust-framework/blob/v0.3.0/docs/upgrade.md).

## 0.3.0 — 2026-12-04

- Requires laravel-rust 0.2 (`laravel-rust = "0.2"`). This crate doesn't declare migrations, so `migrations!` moving to module level in 0.2 needs no change here; applications follow the [laravel-rust upgrade guide](https://github.com/laravel/rust-framework/blob/v0.2.0/docs/upgrade.md).
- Dependencies: base64 0.23.

## 0.2.0

- The MCP client: `Client::web` (streamable HTTP, with SSE, sessions, tokens and headers) and `Client::local` (stdio), version negotiation with `server/discover` and the `initialize` fallback, tools, prompts and resources with pagination, tool filters, the response cache, recipes, and named clients from `McpConfig::clients` or `Mcp::register_client`.
- The client's OAuth: protected resource and authorization server discovery with SSRF checks, client ID metadata documents, dynamic client registration, PKCE, the `authorization_code`, `client_credentials` and `refresh_token` grants, and `Mcp::oauth_routes_for`.
- Breaking: `McpConfig` no longer implements `Eq` (its clients hold timeouts in seconds as `f64`).

## 0.1.0

- Initial port of Laravel MCP v1.3.0: servers, tools, resources, resource templates, prompts, completions, skills, tool search, MCP Apps metadata, streamable HTTP and stdio transports, `mcp:start`, `mcp:inspector`, `make:mcp-*`, and testing helpers.
