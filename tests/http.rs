mod common;

use common::protocol_meta;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn message(id: i64, method: &str, mut params: Value) -> Value {
    params["_meta"] = protocol_meta();
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

#[laravel::test(app = common::create)]
async fn it_answers_json_over_http(app: Application) {
    let response = app
        .post("/mcp/example")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "say-hi-tool")
        .json(message(
            1,
            "tools/call",
            json!({ "name": "say-hi-tool", "arguments": { "name": "Ann" } }),
        ))
        .await;

    response
        .assert_ok()
        .assert_header("content-type", "application/json")
        .assert_json_path("result.content.0.text", "Hello, Ann!");
}

#[laravel::test(app = common::create)]
async fn it_serves_legacy_requests_without_mcp_headers(app: Application) {
    app.post("/mcp/example")
        .json(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        )
        .await
        .assert_ok()
        .assert_json_path("result.protocolVersion", "2025-06-18")
        .assert_header_missing("mcp-session-id");

    app.post("/mcp/example")
        .json(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await
        .assert_status(202);
}

#[laravel::test(app = common::create)]
async fn it_streams_server_sent_events(app: Application) {
    let response = app
        .post("/mcp/example")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "streaming-tool")
        .json(message(
            1,
            "tools/call",
            json!({ "name": "streaming-tool", "arguments": { "count": 2 } }),
        ))
        .await;

    response.assert_ok().assert_header("content-type", "text/event-stream");
    let body = response.text();
    let events: Vec<&str> = body.split("\n\n").filter(|event| !event.is_empty()).collect();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|event| event.starts_with("data: ")));
    assert!(events[2].contains("Finished streaming 2 messages."));
}

#[laravel::test(app = common::create)]
async fn it_maps_errors_to_statuses(app: Application) {
    app.post("/mcp/example")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "nope/nope")
        .json(message(1, "nope/nope", json!({})))
        .await
        .assert_status(404)
        .assert_json_path("error.code", -32601);

    app.post("/mcp/example")
        .header("content-type", "application/json")
        .body("{broken")
        .await
        .assert_status(400)
        .assert_json_path("error.code", -32700);
}

#[laravel::test(app = common::create)]
async fn it_rejects_get_and_delete(app: Application) {
    app.get("/mcp/example")
        .await
        .assert_status(405)
        .assert_header("allow", "POST");
    app.delete("/mcp/example")
        .await
        .assert_status(405)
        .assert_header("allow", "POST");
}

#[laravel::test(app = common::create)]
async fn it_validates_the_mcp_headers(app: Application) {
    app.post("/mcp/example")
        .json(message(7, "tools/list", json!({})))
        .await
        .assert_status(400)
        .assert_exact_json(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "error": { "code": -32020, "message": "Header mismatch: The [MCP-Protocol-Version] header is required." },
        }));

    app.post("/mcp/example")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "prompts/list")
        .json(message(7, "tools/list", json!({})))
        .await
        .assert_status(400)
        .assert_json_path(
            "error.message",
            "Header mismatch: The [Mcp-Method] header value [prompts/list] does not match the request body value [tools/list].",
        );

    app.post("/mcp/example")
        .header("MCP-Protocol-Version", "1999-01-01")
        .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .await
        .assert_status(400)
        .assert_json_path("error.code", -32022);
}

#[laravel::test(app = common::create)]
async fn it_validates_the_origin(app: Application) {
    app.post("/mcp/example")
        .header("Origin", "https://evil.example")
        .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .await
        .assert_status(403)
        .assert_json_path("error.message", "Forbidden: The request origin is not allowed.");

    app.post("/mcp/example")
        .header("Origin", "http://localhost:6274")
        .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .await
        .assert_ok();
}

#[laravel::test(app = common::create)]
async fn it_challenges_unauthenticated_requests(app: Application) {
    app.post("/mcp/protected")
        .header("Accept", "text/event-stream, application/json")
        .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .await
        .assert_status(401)
        .assert_header("www-authenticate", "Bearer realm=\"mcp\", error=\"invalid_token\"");

    app.post("/mcp/example")
        .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .await
        .assert_ok()
        .assert_header_missing("www-authenticate");
}

#[laravel::test(app = common::create)]
async fn the_start_command_needs_a_registered_handle(app: Application) {
    app.command("mcp:start missing")
        .await
        .assert_failed()
        .assert_error_output_contains(
            "MCP Server with name [missing] not found. Did you register it using [Mcp::local()]?",
        );
}
