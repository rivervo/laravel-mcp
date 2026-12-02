//! The MCP client: the handshake, tools, prompts, resources, caching, the HTTP transport, OAuth
//! and named clients. Ported from Laravel MCP's `tests/Unit/Client` and `tests/Feature/Client`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel::http::client as http;
use laravel::testing::prelude::*;
use laravel_mcp::client::oauth::{AuthServerDiscovery, OAuthClient, OAuthConfig, WwwAuthenticateChallenge};
use laravel_mcp::client::{AnyClient, Client, ClientConfig, ClientError, Transport};
use laravel_mcp::{JsonRpcException, Mcp, McpConfig, McpServiceProvider, ProtocolVersion};
use serde_json::{Map, Value, json};

fn create() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            let mcp = config.section_mut::<McpConfig>();
            mcp.clients.insert(
                "linear".into(),
                ClientConfig::web("https://mcp.linear.app/mcp")
                    .token("lin-token")
                    .timeout(12.0),
            );
            mcp.clients.insert(
                "playwright".into(),
                ClientConfig::local("npx", ["-y", "@playwright/mcp@latest"]).except_tools(["browser_*"]),
            );
            mcp.clients.insert("broken".into(), ClientConfig::default());
        })
        .with_providers(|providers| {
            providers.add(McpServiceProvider::new().routes(|mcp: &mut Mcp| {
                mcp.register_client("weather", || Client::web("https://weather.example.com/mcp"));
                mcp.oauth_routes_for("linear", |_callback| async { Ok(None) });
            }));
        })
        .create()
}

// ---------------------------------------------------------------------------------------------
// FakeTransport
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct FakeState {
    connected: bool,
    sent: Vec<String>,
    sent_headers: Vec<Vec<(String, String)>>,
    responses: VecDeque<String>,
    timeout_seconds: f64,
    protocol_version: Option<ProtocolVersion>,
    negotiates: bool,
    times_out_on_discover: bool,
    pending_id: Option<Value>,
}

#[derive(Clone, Default)]
struct FakeTransport(Arc<Mutex<FakeState>>);

impl FakeTransport {
    fn new() -> Self {
        Self::default()
    }

    fn negotiating() -> Self {
        let transport = Self::new();
        transport.state().negotiates = true;
        transport
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.0.lock().unwrap()
    }

    fn respond(&self, response: Value) -> &Self {
        self.state().responses.push_back(response.to_string());
        self
    }

    fn sent(&self) -> Vec<Value> {
        self.state()
            .sent
            .iter()
            .map(|message| serde_json::from_str(message).unwrap())
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        self.sent()
            .iter()
            .map(|frame| frame["method"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

impl Transport for FakeTransport {
    fn connect(&mut self) -> BoxFuture<'_, laravel::Result<()>> {
        self.state().connected = true;
        Box::pin(async { Ok(()) })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        self.state().connected = false;
        Box::pin(async {})
    }

    fn send(&mut self, message: String, headers: Vec<(String, String)>) -> BoxFuture<'_, laravel::Result<()>> {
        let result = (|| {
            let mut state = self.state();
            let frame: Value = serde_json::from_str(&message).unwrap_or(Value::Null);
            if frame["method"].is_string() && (frame["id"].is_string() || frame["id"].is_i64()) {
                state.pending_id = Some(frame["id"].clone());
            }
            if state.times_out_on_discover && frame["method"] == "server/discover" {
                state.connected = false;
                return Err(ClientError::Timeout("Timed out while waiting for server response.".into()).into());
            }
            if !state.negotiates && frame["method"] == "server/discover" {
                let id = state.pending_id.clone();
                state.responses.push_front(
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found." } })
                        .to_string(),
                );
                return Ok(());
            }
            state.sent.push(message);
            state.sent_headers.push(headers);
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn receive(&mut self) -> BoxFuture<'_, laravel::Result<String>> {
        let result = (|| {
            let mut state = self.state();
            let raw = state
                .responses
                .pop_front()
                .ok_or_else(|| laravel::Error::msg("No queued responses in FakeTransport."))?;
            let mut frame: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            if frame.get("id").is_some() && (frame.get("result").is_some() || frame.get("error").is_some()) {
                frame["id"] = state.pending_id.clone().unwrap_or(Value::Null);
                return Ok(frame.to_string());
            }
            Ok(raw)
        })();
        Box::pin(async move { result })
    }

    fn set_timeout_seconds(&mut self, seconds: f64) {
        self.state().timeout_seconds = seconds;
    }

    fn recipe(&self) -> Map<String, Value> {
        json!({ "driver": "fake" }).as_object().unwrap().clone()
    }

    fn use_protocol(&mut self, protocol_version: ProtocolVersion) {
        self.state().protocol_version = Some(protocol_version);
    }
}

fn initialize_response(version: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "result": {
        "protocolVersion": version,
        "capabilities": {},
        "serverInfo": { "name": "Test Server", "version": "1.0.0" },
    } })
}

fn discover_response(versions: &[&str]) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "result": {
        "resultType": "complete",
        "supportedVersions": versions,
        "capabilities": { "tools": { "listChanged": false } },
        "instructions": "Be nice.",
        "_meta": { "io.modelcontextprotocol/serverInfo": { "name": "Test Server", "version": "1.0.0" } },
    } })
}

fn method_not_found() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32601, "message": "Method not found." } })
}

fn result(result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 2, "result": result })
}

// ---------------------------------------------------------------------------------------------
// The handshake
// ---------------------------------------------------------------------------------------------

#[laravel::test(app = create)]
async fn probes_discovery_first_and_stays_modern_against_a_modern_server(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport.respond(discover_response(&["2026-07-28"]));

    let client = Client::new(transport.clone(), None);
    client.connect().await?;

    assert_eq!(client.protocol_version().await?, ProtocolVersion::LATEST);
    assert!(client.initialize_result().await.is_none());
    let discovered = client.discover_result().await.unwrap();
    assert_eq!(discovered.supported_versions, ["2026-07-28"]);
    assert_eq!(discovered.server_info.unwrap().name, "Test Server");
    assert_eq!(discovered.instructions.as_deref(), Some("Be nice."));
    assert_eq!(transport.methods(), ["server/discover"]);
    assert_eq!(transport.state().protocol_version, Some(ProtocolVersion::LATEST));
    Ok(())
}

#[laravel::test(app = create)]
async fn falls_back_to_the_handshake_when_discovery_is_not_implemented(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport
        .respond(method_not_found())
        .respond(initialize_response("2025-11-25"));

    let client = Client::new(transport.clone(), None);
    client.connect().await?;

    assert_eq!(client.protocol_version().await?, ProtocolVersion::V2025_11_25);
    assert!(client.discover_result().await.is_none());
    assert_eq!(
        client.initialize_result().await.unwrap().server_info.name,
        "Test Server"
    );
    assert_eq!(
        transport.methods(),
        ["server/discover", "initialize", "notifications/initialized"]
    );
    let initialize = &transport.sent()[1];
    assert_eq!(initialize["params"]["protocolVersion"], "2025-11-25");
    assert!(initialize["params"].get("_meta").is_none());
    Ok(())
}

#[laravel::test(app = create)]
async fn falls_back_to_the_handshake_when_the_discovery_probe_times_out(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport.state().times_out_on_discover = true;
    transport.respond(initialize_response("2025-11-25"));

    let client = Client::new(transport.clone(), None);
    client.connect().await?;

    assert_eq!(client.protocol_version().await?, ProtocolVersion::V2025_11_25);
    assert!(transport.state().connected);
    assert_eq!(transport.methods(), ["initialize", "notifications/initialized"]);
    Ok(())
}

#[laravel::test(app = create)]
async fn does_not_fall_back_when_the_probe_fails_for_another_reason(_app: Application) {
    let transport = FakeTransport::negotiating();
    transport.respond(json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32603, "message": "Internal error" } }));

    let error = Client::new(transport.clone(), None).connect().await.unwrap_err();

    assert!(error.downcast_ref::<JsonRpcException>().is_some());
    assert_eq!(error.to_string(), "Internal error");
    assert_eq!(transport.sent().len(), 1);
}

#[laravel::test(app = create)]
async fn retries_with_a_mutually_supported_version_from_an_unsupported_version_error(
    _app: Application,
) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport
        .respond(json!({ "jsonrpc": "2.0", "id": 1, "error": {
            "code": -32022, "message": "Unsupported protocol version.", "data": { "supported": ["2025-06-18", "1999-01-01"] },
        } }))
        .respond(initialize_response("2025-06-18"));

    let client = Client::new(transport.clone(), None);
    client.connect().await?;

    assert_eq!(client.protocol_version().await?, ProtocolVersion::V2025_06_18);
    assert_eq!(transport.sent()[1]["params"]["protocolVersion"], "2025-06-18");
    Ok(())
}

#[laravel::test(app = create)]
async fn sends_the_required_protocol_metadata_on_every_discovery_era_request(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport
        .respond(discover_response(&["2026-07-28"]))
        .respond(result(json!({ "tools": [] })));

    let client = Client::new(transport.clone(), None);
    client.tools(None, None).await?;

    let list = &transport.sent()[1];
    assert_eq!(list["method"], "tools/list");
    assert_eq!(
        list["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(
        list["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"],
        json!({})
    );
    assert_eq!(
        list["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
        "0.0.1"
    );
    assert!(transport.state().sent_headers[1].contains(&("Mcp-Method".into(), "tools/list".into())));
    Ok(())
}

#[laravel::test(app = create)]
async fn rejects_a_server_that_will_not_settle_on_the_pinned_version(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::negotiating();
    transport.respond(initialize_response("2025-06-18"));

    let client = Client::new(transport.clone(), None)
        .with_protocol_version(Some(ProtocolVersion::V2025_11_25))
        .await?;
    let error = client.connect().await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "The server settled on protocol version [2025-06-18] while [2025-11-25] was requested."
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn rejects_a_protocol_version_this_client_does_not_support(_app: Application) {
    let error = Client::new(FakeTransport::new(), None)
        .with_protocol_version(Some(ProtocolVersion::V2025_03_26))
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "This client does not support protocol version [2025-03-26]. It supports [2026-07-28, 2025-11-25, 2025-06-18]."
    );
}

#[laravel::test(app = create)]
async fn rejects_a_server_with_no_protocol_version_this_client_can_speak(_app: Application) {
    let transport = FakeTransport::negotiating();
    transport.respond(discover_response(&["2099-01-01"]));

    let error = Client::new(transport, None).connect().await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "The server supports protocol versions [2099-01-01]. This client supports [2026-07-28, 2025-11-25, 2025-06-18]."
    );
}

#[laravel::test(app = create)]
async fn answers_a_server_ping_while_waiting(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(json!({ "jsonrpc": "2.0", "id": "server-1", "method": "ping" }))
        .respond(result(json!({})));

    let client = Client::new(transport.clone(), None);
    client.ping().await?;

    let sent = transport.sent();
    assert!(
        sent.iter()
            .any(|frame| frame["id"] == "server-1" && frame["result"] == json!({}))
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Tools, prompts and resources
// ---------------------------------------------------------------------------------------------

#[laravel::test(app = create)]
async fn lists_tools_across_pages_and_filters_them(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(json!({ "tools": [{ "name": "add", "description": "Adds." }, { "name": "admin_reset" }], "nextCursor": "page-2" })))
        .respond(result(json!({ "tools": [{ "name": "subtract", "inputSchema": { "type": "object" } }] })));

    let client = Client::new(transport.clone(), None).except_tools(["admin_*"]);
    let tools = client.tools(None, None).await?;

    assert_eq!(tools.keys().collect::<Vec<_>>(), ["add", "subtract"]);
    assert_eq!(tools["add"].description.as_deref(), Some("Adds."));
    assert_eq!(transport.sent()[3]["params"]["cursor"], "page-2");
    assert!(!client.allows_tool("admin_reset"));
    Ok(())
}

#[laravel::test(app = create)]
async fn a_repeated_cursor_is_refused(_app: Application) {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(json!({ "tools": [{ "name": "a" }], "nextCursor": "same" })))
        .respond(result(json!({ "tools": [{ "name": "b" }], "nextCursor": "same" })));

    let error = Client::new(transport, None).tools(None, None).await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "Repeated tools/list cursor [same] received from server."
    );
}

#[laravel::test(app = create)]
async fn calls_a_tool_through_its_listing(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(json!({ "tools": [{ "name": "add" }] })))
        .respond(result(
            json!({ "content": [{ "type": "text", "text": "3" }], "isError": false }),
        ));

    let client = Client::new(transport.clone(), None);
    let tools = client.tools(None, None).await?;
    let mut arguments = Map::new();
    arguments.insert("a".into(), json!(1));
    let result = tools["add"].call(arguments).await?;

    assert_eq!(result.text(), "3");
    assert!(!result.is_error);
    assert_eq!(
        transport.sent()[3]["params"],
        json!({ "name": "add", "arguments": { "a": 1 } })
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn refuses_a_tool_the_client_hides(_app: Application) {
    let error = Client::new(FakeTransport::new(), None)
        .only_tools(["add"])
        .call_tool("rm", Map::new())
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "MCP tool [rm] is not allowed on this client.");
}

#[laravel::test(app = create)]
async fn gets_prompts_and_reads_resources(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(
            json!({ "prompts": [{ "name": "greet", "arguments": [{ "name": "who" }] }] }),
        ))
        .respond(result(
            json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": "Hello, Taylor" } }] }),
        ))
        .respond(result(
            json!({ "resources": [{ "uri": "file://a", "name": "a", "size": 5 }] }),
        ))
        .respond(result(
            json!({ "contents": [{ "uri": "file://a", "mimeType": "text/plain", "blob": "SGVsbG8=" }] }),
        ));

    let client = Client::new(transport, None);
    let prompts = client.prompts(None, None).await?;
    let prompt = client.get_prompt("greet", Map::new()).await?;
    let resources = client.resources(None, None).await?;
    let resource = client.read_resource("file://a").await?;

    assert_eq!(prompts["greet"].arguments.len(), 1);
    assert_eq!(prompt.to_string(), "Hello, Taylor");
    assert_eq!(resources["file://a"].size, Some(5));
    assert_eq!(resource.mime_type(), Some("text/plain"));
    assert_eq!(resource.to_string(), "Hello");
    Ok(())
}

#[laravel::test(app = create)]
async fn rejects_malformed_payloads(_app: Application) {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(json!({ "tools": [{ "name": "" }] })));

    let error = Client::new(transport, None).tools(None, None).await.unwrap_err();

    assert_eq!(error.to_string(), "Invalid tool payload from server.");
}

// ---------------------------------------------------------------------------------------------
// Caching
// ---------------------------------------------------------------------------------------------

#[laravel::test(app = create)]
async fn serves_a_fresh_result_without_touching_the_transport_again(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport.respond(initialize_response("2025-11-25")).respond(result(
        json!({ "resultType": "complete", "ttlMs": 300_000, "cacheScope": "private", "tools": [{ "name": "add" }] }),
    ));
    let client = Client::new(transport.clone(), None).with_cache(None, None);

    assert_eq!(client.tools(None, None).await?.keys().collect::<Vec<_>>(), ["add"]);
    let sent = transport.sent().len();
    assert_eq!(client.tools(None, None).await?.keys().collect::<Vec<_>>(), ["add"]);
    assert_eq!(transport.sent().len(), sent);
    Ok(())
}

#[laravel::test(app = create)]
async fn does_not_cache_without_a_ttl_or_when_paged(_app: Application) -> laravel::Result<()> {
    let transport = FakeTransport::new();
    transport
        .respond(initialize_response("2025-11-25"))
        .respond(result(json!({ "tools": [{ "name": "add" }] })))
        .respond(result(json!({ "tools": [{ "name": "add" }] })));
    let client = Client::new(transport.clone(), None).with_cache(None, None);

    client.tools(None, None).await?;
    client.tools(None, None).await?;

    assert_eq!(
        transport
            .methods()
            .iter()
            .filter(|method| *method == "tools/list")
            .count(),
        2
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The HTTP transport
// ---------------------------------------------------------------------------------------------

#[laravel::test(app = create)]
async fn drives_a_full_handshake_and_tools_list_over_http(_app: Application) -> laravel::Result<()> {
    let fake = http::fake().with(
        "mcp.example.com/*",
        http::sequence()
            .push(http::response().status(400).body("Bad Request"))
            .push(http::response().header("MCP-Session-Id", "session-1").json({
                let mut response = initialize_response("2025-11-25");
                response["id"] = json!(2);
                response
            }))
            .push(http::response().status(202))
            .push(
                http::response()
                    .header("Content-Type", "text/event-stream")
                    .body(format!(
                        ": comment\n\ndata: {}\n\n",
                        json!({ "jsonrpc": "2.0", "id": 3, "result": { "tools": [{ "name": "add" }] } })
                    )),
            ),
    );

    let client = Client::web("https://mcp.example.com/mcp")
        .with_token("secret")
        .with_headers([("X-Readonly", "true")]);
    let tools = client.tools(None, None).await?;

    assert_eq!(tools.keys().collect::<Vec<_>>(), ["add"]);
    let sent = fake.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].header("authorization"), Some("Bearer secret"));
    assert_eq!(sent[0].header("x-readonly"), Some("true"));
    assert_eq!(sent[0].header("mcp-protocol-version"), Some("2026-07-28"));
    assert!(
        sent[1].header("mcp-protocol-version").is_none(),
        "initialize carries no version header"
    );
    assert_eq!(sent[3].header("mcp-session-id"), Some("session-1"));
    assert_eq!(sent[3].header("mcp-protocol-version"), Some("2025-11-25"));
    Ok(())
}

#[laravel::test(app = create)]
async fn a_401_requires_authorization_with_the_challenge(_app: Application) {
    let _fake = http::fake().with(
        "mcp.example.com/*",
        http::response()
            .status(401)
            .header("WWW-Authenticate", r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource", scope="mcp:use""#),
    );

    let error = Client::web("https://mcp.example.com/mcp")
        .tools(None, None)
        .await
        .unwrap_err();
    let error = error.downcast_ref::<ClientError>().unwrap();

    assert!(matches!(error, ClientError::AuthorizationRequired { .. }));
    assert_eq!(
        error.resource_metadata_url(),
        Some("https://mcp.example.com/.well-known/oauth-protected-resource")
    );
    assert_eq!(
        error.query(),
        [
            (
                "resource_metadata",
                "https://mcp.example.com/.well-known/oauth-protected-resource".to_owned()
            ),
            ("scope", "mcp:use".to_owned())
        ]
    );
}

#[laravel::test(app = create)]
async fn tools_return_the_default_when_authorization_is_required(_app: Application) -> laravel::Result<()> {
    let _fake = http::fake().with("mcp.example.com/*", http::response().status(401));

    let tools = Client::web("https://mcp.example.com/mcp")
        .tools(None, Some(Default::default()))
        .await?;

    assert!(tools.is_empty());
    Ok(())
}

#[laravel::test(app = create)]
async fn does_not_follow_a_redirect(_app: Application) {
    let _fake = http::fake().with(
        "mcp.example.com/*",
        http::response()
            .status(302)
            .header("Location", "https://evil.example.com"),
    );

    let error = Client::web("https://mcp.example.com/mcp").ping().await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("responded with a redirect [302], which is not followed."),
        "{error}"
    );
}

#[test]
fn parses_www_authenticate_challenges() {
    let challenge = WwwAuthenticateChallenge::parse(Some(
        r#"Bearer error="invalid_token", error_description="The token expired", scope=mcp:use"#,
    ));

    assert_eq!(challenge.error.as_deref(), Some("invalid_token"));
    assert_eq!(challenge.error_description.as_deref(), Some("The token expired"));
    assert_eq!(challenge.scope.as_deref(), Some("mcp:use"));
    assert_eq!(
        WwwAuthenticateChallenge::parse(None),
        WwwAuthenticateChallenge::default()
    );
}

// ---------------------------------------------------------------------------------------------
// OAuth
// ---------------------------------------------------------------------------------------------

/// One resolver for every test, as they run in parallel: `internal.example.com` is private.
fn resolve_hosts() {
    AuthServerDiscovery::resolve_hosts_using(Some(|host: &str| {
        vec![if host.starts_with("internal.") {
            "10.0.0.5".to_owned()
        } else {
            "93.184.216.34".to_owned()
        }]
    }));
}

fn oauth_endpoints() -> http::HttpFake {
    http::fake()
        .with(
            "mcp.example.com/.well-known/oauth-protected-resource/mcp",
            json!({ "resource": "https://mcp.example.com/mcp", "authorization_servers": ["https://auth.example.com"], "scopes_supported": ["mcp:use"] }),
        )
        .with(
            "auth.example.com/.well-known/oauth-authorization-server",
            json!({
                "issuer": "https://auth.example.com",
                "authorization_endpoint": "https://auth.example.com/authorize",
                "token_endpoint": "https://auth.example.com/token",
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["client_secret_basic"],
            }),
        )
        .with("auth.example.com/token", json!({ "access_token": "at-1", "expires_in": 3600, "token_type": "Bearer" }))
}

#[laravel::test(app = create)]
async fn client_credentials_discover_the_server_and_request_a_token(_app: Application) -> laravel::Result<()> {
    resolve_hosts();
    let fake = oauth_endpoints();
    let config = OAuthConfig {
        client_id: Some("app".into()),
        client_secret: Some("shh".into()),
        scope: None,
        redirect_uri: None,
    };

    let token = OAuthClient::new(
        config,
        "https://mcp.example.com/mcp".into(),
        None,
        None,
        None,
        Vec::new(),
    )
    .client_credentials()
    .await?;

    assert_eq!(token.access_token, "at-1");
    assert!(token.expires_at.is_some());
    fake.assert_sent(|request| {
        request.url().contains("auth.example.com/token")
            && request
                .header("authorization")
                .is_some_and(|value| value.starts_with("Basic "))
            && String::from_utf8_lossy(request.body()).contains("grant_type=client_credentials")
            && String::from_utf8_lossy(request.body()).contains("scope=mcp%3Ause")
            && String::from_utf8_lossy(request.body()).contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp")
    });
    Ok(())
}

#[laravel::test(app = create)]
async fn discovery_refuses_insecure_and_internal_endpoints(_app: Application) {
    resolve_hosts();
    let discovery = AuthServerDiscovery::new();

    let insecure = discovery
        .discover("http://mcp.example.com/mcp", None)
        .await
        .unwrap_err();
    let internal = discovery
        .discover(
            "https://mcp.example.com/mcp",
            Some("https://internal.example.com/metadata"),
        )
        .await
        .unwrap_err();

    assert_eq!(
        insecure.to_string(),
        "OAuth endpoint [http://mcp.example.com/.well-known/oauth-protected-resource/mcp] must be served over HTTPS."
    );
    assert_eq!(
        internal.to_string(),
        "OAuth endpoint [https://internal.example.com/metadata] cannot use a private, internal, or unresolvable host."
    );
}

#[laravel::test(app = create)]
async fn discovery_refuses_a_mismatched_issuer(_app: Application) {
    resolve_hosts();
    let _fake = http::fake()
        .with("mcp.example.com/.well-known/oauth-protected-resource/mcp", json!({ "authorization_servers": ["https://auth.example.com"] }))
        .with(
            "auth.example.com/.well-known/oauth-authorization-server",
            json!({ "issuer": "https://other.example.com", "authorization_endpoint": "https://auth.example.com/a", "token_endpoint": "https://auth.example.com/t" }),
        );

    let error = AuthServerDiscovery::new()
        .discover("https://mcp.example.com/mcp", None)
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "Authorization server issuer [https://other.example.com] did not match the expected issuer [https://auth.example.com]."
    );
}

// ---------------------------------------------------------------------------------------------
// Named clients and routes
// ---------------------------------------------------------------------------------------------

#[laravel::test(app = create)]
async fn named_clients_come_from_the_configuration_and_factories(_app: Application) -> laravel::Result<()> {
    let linear = laravel_mcp::client::client("linear").await?;
    let playwright = laravel_mcp::client::client("playwright").await?;
    let weather = laravel_mcp::client::client("weather").await?;

    assert!(matches!(linear, AnyClient::Web(_)));
    assert_eq!(linear.client().name().as_deref(), Some("linear"));
    assert_eq!(linear.client().recipe().await, json!({ "name": "linear" }));
    assert!(matches!(playwright, AnyClient::Client(_)));
    assert!(!playwright.client().allows_tool("browser_navigate"));
    assert!(matches!(weather, AnyClient::Web(_)));

    let missing = laravel_mcp::client::client("nope").await.unwrap_err();
    let broken = laravel_mcp::client::client("broken").await.unwrap_err();
    assert_eq!(missing.to_string(), "MCP client [nope] has not been registered.");
    assert_eq!(
        broken.to_string(),
        "MCP client [broken] must define a [url] or [command]."
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn a_recipe_rebuilds_an_unnamed_client(_app: Application) -> laravel::Result<()> {
    let client = Client::web("https://mcp.example.com/mcp")
        .with_token("t")
        .with_timeout(5.0)
        .only_tools(["add"]);

    let recipe = client.recipe().await;
    let rebuilt = Client::from_recipe(&recipe).await?;

    assert_eq!(
        recipe["transport"],
        json!({ "driver": "http", "url": "https://mcp.example.com/mcp", "token": "t", "headers": {}, "timeoutSeconds": 5.0 })
    );
    assert_eq!(rebuilt.recipe().await, recipe);
    Ok(())
}

#[laravel::test(app = create)]
async fn serves_the_client_id_metadata_document(app: Application) {
    let response = app.get("/mcp/oauth/linear/client-metadata.json").await;

    response
        .assert_ok()
        .assert_header_contains("cache-control", "max-age=3600");
    let document: Value = serde_json::from_str(&response.text()).unwrap();
    assert_eq!(
        document["client_id"],
        "http://localhost/mcp/oauth/linear/client-metadata.json"
    );
    assert_eq!(
        document["redirect_uris"],
        json!(["http://localhost/mcp/oauth/linear/callback"])
    );
    assert_eq!(document["token_endpoint_auth_method"], "none");
}

#[laravel::test(app = create)]
async fn talks_to_a_subprocess_over_stdio(_app: Application) -> laravel::Result<()> {
    let script = concat!(
        "read l; echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32601,\"message\":\"Method not found.\"}}'; ",
        "read l; echo '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"serverInfo\":{\"name\":\"sh\",\"version\":\"1\"}}}'; ",
        "read l; read l; echo '{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"tools\":[{\"name\":\"echo\"}]}}'; ",
        "sleep 1",
    );
    let client = Client::local("sh", ["-c", script], [("LANG", "C")]).with_timeout(5.0);

    let tools = client.tools(None, None).await?;

    assert_eq!(tools.keys().collect::<Vec<_>>(), ["echo"]);
    assert_eq!(client.server_info().await?.unwrap().name, "sh");
    client.disconnect().await;
    assert!(!client.connected().await);
    Ok(())
}

#[laravel::test(app = create)]
async fn a_missing_command_fails_to_start(_app: Application) {
    let error = Client::local(
        "definitely-not-a-command",
        Vec::<String>::new(),
        Vec::<(String, String)>::new(),
    )
    .ping()
    .await
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "Failed to start process [definitely-not-a-command]. Make sure the command exists."
    );
}
