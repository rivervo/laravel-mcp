# Laravel MCP for Laravel Rust

Build [Model Context Protocol](https://modelcontextprotocol.io) servers that let AI clients use your application's tools, resources, and prompts.

> **Community port.** `laravel-mcp` is a Rust port of [Laravel MCP](https://github.com/laravel/mcp) **v1.3.0**, maintained by Rivervo. It is not an official package of Laravel.

## Installation

```shell
cargo add laravel-mcp
```

Register the provider in `src/app.rs`, with the servers you serve (the counterpart of `routes/ai.php`):

```rust
use laravel_mcp::{Mcp, McpServiceProvider};

use crate::mcp::servers::WeatherServer;

fn ai(mcp: &mut Mcp) {
    mcp.web("/mcp/weather", WeatherServer);
    mcp.local("weather", WeatherServer);
}

Application::configure().with_providers(|providers| {
    providers.add(McpServiceProvider::new().routes(ai));
})
```

There are no migrations. Settings (all optional):

| Env | Default | PHP config |
| --- | --- | --- |
| `MCP_ALLOWED_ORIGINS` (comma-separated, `*` allows all) | none | `mcp.allowed_origins` |
| `MCP_TOOL_SEARCH_MAX_TOOL_CALLS` | `10` | `mcp.tool_search.max_tool_calls` |
| `MCP_TOOL_SEARCH_MAX_OUTPUT_BYTES` | `65536` | `mcp.tool_search.max_output_bytes` |

Laravel MCP's PHP config has no environment variables for these keys; the port adds them. You can also set them in `with_config` through `McpConfig`.

## Creating servers

```shell
laravel make:mcp-server WeatherServer
```

A server overrides the methods for what it offers, as a PHP server sets its properties:

```rust
use laravel_mcp::server::{Prompts, Resources, Server, Tools};

pub struct WeatherServer;

impl Server for WeatherServer {
    fn name(&self) -> String { "Weather Server".into() }
    fn version(&self) -> String { "1.0.0".into() }
    fn instructions(&self) -> String { "This server provides weather information and forecasts.".into() }

    fn tools(&self, tools: &mut Tools) {
        tools.add(CurrentWeatherTool);
    }

    fn resources(&self, resources: &mut Resources) {
        resources.add(WeatherGuidelinesResource);
    }

    fn prompts(&self, prompts: &mut Prompts) {
        prompts.add(DescribeWeatherPrompt);
    }
}
```

Other knobs: `icons`, `capabilities` (`capabilities.add("completions")`), `methods` (JSON-RPC methods of your own, `addMethod`), `cache_hints` / `cacheable` (`#[Cacheable]`), `max_pagination_length` (50), `default_pagination_length` (15), `supported_protocol_versions`, `boot`.

### Web servers and authentication

`mcp.web(uri, server)` registers `POST` (the streamable HTTP transport) and `GET`/`DELETE` answering `405`. The route runs `ValidateOrigin`, `ReorderJsonAccept`, `ValidateMcpHeaders`, and `AddWwwAuthenticateHeader`, then the middleware you add — such as a guard:

```rust
mcp.web("/mcp/weather", WeatherServer).middleware(Authenticate::via::<ApiTokens>());
```

Unauthenticated requests get `401` with `WWW-Authenticate: Bearer realm="mcp", error="invalid_token"`, or with `resource_metadata="…"` when you set `AddWwwAuthenticateHeader::resolve_resource_metadata_url_using(...)`. Inside a tool, `request.user::<User>().await?` returns the guard's user.

### Local servers

`mcp.local("weather", WeatherServer)` makes the server available on stdio: `laravel mcp:start weather`. `laravel mcp:inspector weather` (or a web route's URI) opens the MCP Inspector (`npx @modelcontextprotocol/inspector`).

## Tools

```shell
laravel make:mcp-tool CurrentWeatherTool
```

```rust
use laravel_mcp::schema::{JsonSchema, Properties};
use laravel_mcp::{Reply, Request, Response, Tool, ToolAnnotations};

pub struct CurrentWeatherTool;

impl Tool for CurrentWeatherTool {
    fn description(&self) -> String {
        "Fetches the current weather forecast for a specified location.".into()
    }

    fn schema(&self, schema: &JsonSchema) -> Properties {
        vec![
            ("location".into(), schema.string().description("The location to get the weather for.").required()),
            ("units".into(), schema.string().enum_values(["celsius", "fahrenheit"]).default("celsius")),
        ]
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::new().read_only().idempotent()
    }

    async fn should_register(&self, request: &Request) -> bool {
        request.user::<User>().await.ok().flatten().is_some()
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let location = request.string("location").unwrap_or_default();

        Ok(Response::text(format!("It's sunny in {location}.")).into())
    }
}
```

- Name, title, and description default to the type's name (`current-weather-tool`, `Current Weather Tool`), like PHP; override the methods instead of `#[Name]`, `#[Title]`, `#[Description]`.
- `output_schema` describes structured output. `Response::structured(json!({...}))` returns `structuredContent` plus its JSON text.
- Validation: `request.validate(Rules::new().field(...)).await?` or `request.validated::<T>().await?`; the tool answers with an error result listing the messages. Other errors answer `"An internal server error occurred."` (or the message in debug mode).
- Responses: `Response::text`, `error`, `json`, `structured`, `image`, `audio`, `blob`, `resource_link`, `html`, `view`, `from_storage`, `notification`, `progress`; `with_meta` on responses and on `ResponseFactory` (result `_meta`); `Response::make(vec![...])`.
- Streaming: return `Reply::stream(try_stream! { yield Response::progress(1, Some(3.into()), None); ... yield Response::text("Done"); })`. Over HTTP this is sent as server-sent events; progress notifications get the request's `progressToken`. As in PHP, returning several responses (`Vec<Response>`) is streamed too.
- Tool search: `tools.search(|catalog| { catalog.add(A).add(B); })` replaces the catalog with `search_tools` and `execute_tools`.

## Resources

```rust
impl Resource for WeatherGuidelinesResource {
    fn description(&self) -> String { "Comprehensive guidelines for using the Weather API.".into() }
    fn annotations(&self) -> ResourceAnnotations { ResourceAnnotations::new().audience([Role::User]).priority(0.9) }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Ok(Response::text("Weather API Guidelines...").into())
    }
}
```

URI defaults to `file://resources/<name>`, MIME type to `text/plain`. A resource template returns `uri_template()` (`UriTemplate::new("file://users/{userId}/files/{fileId}")`); the handler receives the variables as arguments and `request.uri()`. `cacheable()` sets cache hints for reads. `complete()` offers argument completions (the `Completable` interface).

App resources (MCP Apps): return `Some(AppMeta::new()...)` from `app()`; the MIME type becomes `text/html;profile=mcp-app` and the URI `ui://resources/<name>`. Views extend the `mcp::app.html` layout (the `<x-mcp::app>` component), which loads the MCP Apps SDK. Tools link to them with `renders_app()`.

## Prompts

```rust
impl Prompt for DescribeWeatherPrompt {
    fn arguments(&self) -> Vec<Argument> {
        vec![Argument::new("tone", "The tone to use in the weather description.").required()]
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        Ok(vec![
            Response::text("You are a weather assistant.").as_assistant(),
            Response::text("What is the weather like in New York City?"),
        ]
        .into())
    }
}
```

## Skills

`skills.add(MySkill)` (a `Skill` with `path()`) or `skills.directory("skills/release-checklist")` offers a skill directory (with `SKILL.md` frontmatter) through the skills extension (`skills/list`, `skills/get`) and as resources. `laravel make:mcp-skill ReleaseChecklist`.

## Protocol

The server negotiates like v1.3.0: modern (stateless) requests carry `io.modelcontextprotocol/protocolVersion` (`2026-07-28`) and client capabilities in `_meta`, use `server/discover`, and get `resultType`, cache hints, and `serverInfo` in results; legacy clients use `initialize` (`2025-11-25`, `2025-06-18`, `2025-03-26`) and `ping`. No sessions are kept (no `Mcp-Session-Id`), as in v1.3.0. Lists paginate with an opaque cursor. `subscriptions/listen` acknowledges subscriptions. Mirrored `Mcp-Param-*` headers (`x-mcp-header`, set with `Type::mcp_header`) are checked against the body.

## Testing

```rust
use laravel_mcp::testing::TestsServer;

#[laravel::test(app = create)]
async fn it_reports_the_weather(_app: Application) {
    WeatherServer
        .acting_as(&user)
        .tool(CurrentWeatherTool, json!({ "location": "New York City" }))
        .await
        .assert_ok()
        .assert_see(["sunny"]);

    WeatherServer.tools().await.assert_registered(&["current-weather-tool"]);
}
```

Also `prompt`, `resource`, `completion`, `with_client_capabilities`, and the assertions `assert_has_errors`, `assert_not_registered`, `assert_sent_notification`, `assert_sent_progress`, `assert_error_code`, the `assert_*structured_content*` family, `assert_authenticated_as`, and completion assertions.

## Client

Connect to other MCP servers and use their tools, prompts, and resources: `laravel_mcp::client`.

```rust,ignore
use laravel_mcp::client::Client;

// A server behind a URL, over streamable HTTP.
let github = Client::web("https://api.githubcopilot.com/mcp/")
    .with_token("secret")
    .with_headers([("X-MCP-Readonly", "true")]);

for (name, tool) in github.tools(None, None).await? {
    println!("{name}: {}", tool.description.clone().unwrap_or_default());
}

// A server run as a subprocess, over stdio.
let playwright = Client::local("npx", ["-y", "@playwright/mcp@latest", "--headless"], [("CI", "1")]);
let result = playwright.call_tool("browser_navigate", serde_json::Map::new()).await?;
println!("{}", result.text());
```

The client negotiates like v1.3.0: it probes `server/discover` and falls back to the `initialize` handshake for older servers, or uses the version you pin with `with_protocol_version`. It answers server pings, follows no redirects, renews an expired session, and retries a tool call once when its mirrored headers changed. `with_cache` caches cacheable results for as long as the server's `ttlMs` says; `only_tools` and `except_tools` (with `*`) choose the tools it offers; `with_timeout` sets how long it waits.

Named clients come from `McpConfig::clients` (`mcp.clients`) or `register_client`, and are built once:

```rust,ignore
use laravel_mcp::client::ClientConfig;

laravel::Application::configure()
    .with_config(|config, env| {
        let mcp = config.section_mut::<laravel_mcp::McpConfig>();
        mcp.clients.insert("linear".into(), ClientConfig::web("https://mcp.linear.app/mcp").token(env.get("MCP_LINEAR_TOKEN").unwrap_or_default()));
        mcp.clients.insert("playwright".into(), ClientConfig::local("npx", ["-y", "@playwright/mcp@latest", "--headless"]));
    })
    .with_providers(|providers| {
        providers.add(McpServiceProvider::new().routes(|mcp| {
            mcp.register_client("weather", || laravel_mcp::client::Client::web("https://weather.example.com/mcp"));
        }));
    });

let linear = laravel_mcp::client::client("linear").await?;
let tools = linear.client().tools(None, None).await?;
```

### OAuth

A web client `with_oauth` gets its tokens from the server's authorization server: discovery of the protected resource and authorization server metadata (refusing insecure, internal, and mismatched endpoints), the client ID metadata document or dynamic client registration, PKCE with S256, and the `client_credentials`, `authorization_code`, and `refresh_token` grants. `oauth_routes_for` registers the routes of the authorization code flow for a named client:

```rust,ignore
mcp.oauth_routes_for("linear", |callback| async move {
    // Store callback.token for the user, then send them on.
    Ok(None)
});
```

`GET /mcp/linear/connect` sends the user to the authorization server, `GET /mcp/oauth/linear/callback` exchanges the code and calls your handler, and `GET /mcp/oauth/linear/client-metadata.json` serves the client ID metadata document. A request that needs a token fails with `ClientError::AuthorizationRequired`, whose `query()` holds the `resource_metadata` and `scope` to pass to the connect route.

## Differences from PHP

- Attributes (`#[Name]`, `#[Description]`, `#[Uri]`, `#[MimeType]`, `#[Icon]`, `#[Cacheable]`, `#[IsReadOnly]`, `#[AppMeta]`, `#[RendersApp]`, …) are trait methods. Annotation kinds are checked at compile time (`ToolAnnotations` vs `ResourceAnnotations`) instead of at runtime.
- Handlers return `laravel::Result<Reply>`; dependency injection is `laravel::resolve::<T>()` instead of `handle()` parameters. `should_register` and `complete` receive the request directly.
- `Response::structured` and invalid annotations panic where PHP throws `InvalidArgumentException`.
- Enum completions: pass the variants' values to `CompletionResponse::match_items` (no `EnumCompletionResponse`).
- `assertStructuredContent(fn (AssertableJson $json))` is `assert_structured_content_matches(|value| ...)` with the raw JSON (Laravel Rust has no public `AssertableJson` constructor); list assertions take names (`assert_registered(&["name"])`).
- `make:mcp-*` writes Rust files under `src/mcp/<kind>/` from Rust stubs (customizable in `stubs/`); you add the `mod` line. The app view is a MiniJinja template.
- A streamed handler that fails partway (prompts/resources) sends a JSON-RPC error event; PHP throws out of the stream.
- Skills frontmatter keeps YAML timestamps as written (PHP normalizes date-times to ATOM).
- `Type::keyword` / `Type::mcp_header` exist because Rust tools can't override `toArray()` to add `x-mcp-header`.
- The client: PHP's `Client` and `WebClient` subclass are a `Client` and a `WebClient` that dereferences to it; named clients are an `AnyClient`. `Client::recipe()` and `Client::from_recipe()` are `__serialize()` and `__unserialize()`. The response cache's keys hash JSON instead of PHP's `serialize()`. Clients aren't disconnected when the application terminates (Laravel Rust has no terminating callback); call `ClientManager::disconnect_all()`. The OAuth routes are found by their names (`mcp.oauth.{client}.callback`...) through `client::oauth::routes::url`, and the callback handler gets an `OAuthCallback` instead of container-injected parameters.
- `McpConfig::clients` has no example clients; PHP's published `config/mcp.php` lists GitHub, Linear, and Playwright.

## Not yet ported

- OAuth **server** routes (`Mcp::oauthRoutes()`: `.well-known` metadata, dynamic client registration controller, authorize view, `AddAuthorizationFramingHeaders`) — they depend on Laravel Passport, which Laravel Rust doesn't have. The `WWW-Authenticate` challenge is ported.
- Porting the remainder of the PHP test suite (the port has 71 integration/unit tests plus doctests covering every area; PHP has ~1,100).
- Publishing (`vendor:publish` of stubs/views/config).

## License

MIT. See [LICENSE.md](LICENSE.md).
