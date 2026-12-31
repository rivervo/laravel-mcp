mod common;

use common::{ExampleServer, SearchServer, SkillsServer, protocol_meta};
use laravel::testing::prelude::*;
use laravel_mcp::server::{Origin, RunningServer, Server, Tools};
use laravel_mcp::{Reply, Request, Response, Tool};
use serde_json::{Value, json};

async fn send(server: impl Server, message: Value) -> Vec<Value> {
    let running = RunningServer::start(&server);
    running
        .handle(&message.to_string(), &Origin::local())
        .await
        .expect("the server answers")
        .messages()
        .await
        .iter()
        .map(|message| serde_json::from_str(message).unwrap())
        .collect()
}

async fn raw(body: &str) -> Value {
    let running = RunningServer::start(&ExampleServer);
    let messages = running.handle(body, &Origin::local()).await.unwrap().messages().await;
    serde_json::from_str(&messages[0]).unwrap()
}

fn request(id: i64, method: &str, mut params: Value) -> Value {
    params["_meta"] = protocol_meta();
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

#[laravel::test(app = common::create)]
async fn it_answers_the_legacy_initialize_handshake(_app: Application) {
    for version in ["2025-11-25", "2025-06-18", "2025-03-26"] {
        let response = &send(
            ExampleServer,
            json!({ "jsonrpc": "2.0", "id": 456, "method": "initialize", "params": { "protocolVersion": version } }),
        )
        .await[0];

        assert_eq!(response["id"], 456);
        assert_eq!(response["result"]["protocolVersion"], version);
        assert_eq!(response["result"]["serverInfo"]["name"], "Laravel MCP Server");
        assert!(response["result"].get("resultType").is_none());
        assert!(response["result"].get("_meta").is_none());
    }

    let fallback = &send(
        ExampleServer,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }),
    )
    .await[0];
    assert_eq!(fallback["result"]["protocolVersion"], "2025-11-25");
}

#[laravel::test(app = common::create)]
async fn it_discovers_the_server_with_cache_hints_and_server_info(_app: Application) {
    let response = &send(ExampleServer, request(456, "server/discover", json!({}))).await[0];

    assert_eq!(
        response,
        &json!({
            "jsonrpc": "2.0",
            "id": 456,
            "result": {
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "private",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "listChanged": false },
                    "prompts": { "listChanged": false },
                    "completions": {},
                },
                "instructions": "    This MCP server lets AI agents interact with our Laravel application.",
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": { "name": "Laravel MCP Server", "version": "0.0.1" },
                },
            },
        })
    );
}

#[laravel::test(app = common::create)]
async fn it_rejects_requests_without_protocol_metadata_or_with_an_unsupported_version(_app: Application) {
    let missing = &send(
        ExampleServer,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/clientCapabilities": {} } } }),
    )
    .await[0];
    assert_eq!(missing["error"]["code"], -32602);
    assert_eq!(
        missing["error"]["message"],
        "Invalid params: The request [_meta] is missing the required [io.modelcontextprotocol/protocolVersion] member."
    );

    let unsupported = &send(
        ExampleServer,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "1999-01-01",
            "io.modelcontextprotocol/clientCapabilities": {},
        } } }),
    )
    .await[0];
    assert_eq!(unsupported["error"]["code"], -32022);
    assert_eq!(
        unsupported["error"]["data"],
        json!({ "supported": ["2026-07-28"], "requested": "1999-01-01" })
    );
}

#[laravel::test(app = common::create)]
async fn it_answers_protocol_errors(_app: Application) {
    assert_eq!(
        raw("{not json").await,
        json!({ "jsonrpc": "2.0", "error": { "code": -32700, "message": "Parse error: Invalid JSON was received by the server." } })
    );
    for body in ["null", "1", "\"string\"", "true", "[1]"] {
        assert_eq!(
            raw(body).await,
            json!({ "jsonrpc": "2.0", "error": { "code": -32600, "message": "Invalid Request: The request must be a JSON object." } })
        );
    }
    assert_eq!(
        raw(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#).await["error"]["message"],
        "Invalid Request: The [id] member must be a string, number."
    );
    let unknown = raw(&request(1, "unknown/method", json!({})).to_string()).await;
    assert_eq!(
        unknown["error"],
        json!({ "code": -32601, "message": "The method [unknown/method] was not found." })
    );

    let ping = raw(&request(1, "ping", json!({})).to_string()).await;
    assert_eq!(ping["error"]["code"], -32601, "ping is only for legacy clients");

    let typed = raw(&request(1, "tools/call", json!({ "name": ["x"] })).to_string()).await;
    assert_eq!(
        typed["error"],
        json!({ "code": -32602, "message": "The name field must be a string." })
    );

    let running = RunningServer::start(&ExampleServer);
    let notification = running
        .handle(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &Origin::local(),
        )
        .await
        .unwrap()
        .messages()
        .await;
    assert!(notification.is_empty());
}

#[laravel::test(app = common::create)]
async fn it_lists_tools_with_their_schemas_and_paginates(_app: Application) {
    let response = &send(ExampleServer, request(1, "tools/list", json!({ "per_page": 2 }))).await[0];
    let tools = response["result"]["tools"].as_array().unwrap();

    assert_eq!(tools.len(), 2);
    assert_eq!(
        tools[0],
        json!({
            "name": "say-hi-tool",
            "title": "Say Hi Tool",
            "description": "This tool says hello to a person",
            "inputSchema": {
                "properties": { "name": { "description": "The name of the person to greet", "type": "string" } },
                "type": "object",
                "required": ["name"],
            },
            "annotations": { "title": "Say Hi Tool" },
        })
    );
    let cursor = response["result"]["nextCursor"].as_str().unwrap().to_owned();

    let next = &send(
        ExampleServer,
        request(2, "tools/list", json!({ "per_page": 10, "cursor": cursor })),
    )
    .await[0];
    let names: Vec<&str> = next["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["streaming-tool", "structured-content-tool", "failing-tool"]);
    assert!(next["result"].get("nextCursor").is_none());

    let structured = &next["result"]["tools"][1];
    assert_eq!(structured["annotations"]["readOnlyHint"], true);
    assert_eq!(structured["outputSchema"]["required"], json!(["temperature"]));

    let invalid = &send(ExampleServer, request(3, "tools/list", json!({ "per_page": 0 }))).await[0];
    assert_eq!(invalid["error"]["message"], "The per page field must be at least 1.");
}

#[laravel::test(app = common::create)]
async fn it_calls_tools(_app: Application) {
    let response = &send(
        ExampleServer,
        request(
            1,
            "tools/call",
            json!({ "name": "say-hi-tool", "arguments": { "name": "John Doe" } }),
        ),
    )
    .await[0];
    assert_eq!(
        response["result"]["content"],
        json!([{ "type": "text", "text": "Hello, John Doe!" }])
    );
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(response["result"]["resultType"], "complete");

    let invalid = &send(
        ExampleServer,
        request(2, "tools/call", json!({ "name": "say-hi-tool", "arguments": {} })),
    )
    .await[0];
    assert_eq!(invalid["result"]["isError"], true);
    assert_eq!(invalid["result"]["content"][0]["text"], "The name field is required.");

    let missing = &send(ExampleServer, request(3, "tools/call", json!({ "name": "nope" }))).await[0];
    assert_eq!(
        missing["error"],
        json!({ "code": -32602, "message": "Tool [nope] not found." })
    );

    let hidden = &send(
        ExampleServer,
        request(4, "tools/call", json!({ "name": "hidden-tool" })),
    )
    .await[0];
    assert_eq!(hidden["error"]["message"], "Tool [hidden-tool] not found.");

    let arguments = &send(
        ExampleServer,
        request(5, "tools/call", json!({ "name": "say-hi-tool", "arguments": [1] })),
    )
    .await[0];
    assert_eq!(
        arguments["error"]["message"],
        "Invalid params: The [arguments] member must be an object."
    );
}

#[laravel::test(app = common::create)]
async fn it_hides_tool_failures_outside_debug_mode(_app: Application) {
    let response = &send(
        ExampleServer,
        request(1, "tools/call", json!({ "name": "failing-tool" })),
    )
    .await[0];

    assert_eq!(response["result"]["isError"], true);
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text == "An internal server error occurred." || text == "the database is down");
}

#[laravel::test(app = common::create)]
async fn it_returns_structured_content_with_result_meta(_app: Application) {
    let response = &send(
        ExampleServer,
        request(1, "tools/call", json!({ "name": "structured-content-tool" })),
    )
    .await[0];

    assert_eq!(
        response["result"]["structuredContent"],
        json!({ "temperature": 22.5, "conditions": "Sunny" })
    );
    assert_eq!(
        response["result"]["content"][0]["text"],
        r#"{"temperature":22.5,"conditions":"Sunny"}"#
    );
    assert_eq!(response["result"]["_meta"]["source"], "weather");
    assert!(
        response["result"]["_meta"]
            .get("io.modelcontextprotocol/serverInfo")
            .is_some()
    );
}

#[laravel::test(app = common::create)]
async fn it_streams_notifications_before_the_result(_app: Application) {
    let mut message = request(
        1,
        "tools/call",
        json!({ "name": "streaming-tool", "arguments": { "count": 2 } }),
    );
    message["params"]["_meta"]["progressToken"] = json!("token-1");
    let messages = send(ExampleServer, message).await;

    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["method"], "stream/progress");
    assert_eq!(messages[0]["params"]["message"], "Processing item 1 of 2");
    assert_eq!(
        messages[2],
        json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progressToken": "token-1", "progress": 2, "total": 2, "message": "Done" } })
    );
    assert_eq!(
        messages[3]["result"]["content"][0]["text"],
        "Finished streaming 2 messages."
    );

    let without_token = send(
        ExampleServer,
        request(
            2,
            "tools/call",
            json!({ "name": "streaming-tool", "arguments": { "count": 1 } }),
        ),
    )
    .await;
    assert_eq!(without_token.len(), 2, "progress without a token is dropped");

    let legacy = send(
        ExampleServer,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "say-hi-twice-tool", "arguments": { "name": "Ann" } } }),
    )
    .await;
    assert_eq!(legacy.len(), 1);
    assert!(legacy[0]["result"].get("resultType").is_none());
    assert_eq!(legacy[0]["result"]["content"][1]["text"], "Hello again, Ann!");
}

#[laravel::test(app = common::create)]
async fn it_lists_and_reads_resources_and_templates(_app: Application) {
    let list = &send(ExampleServer, request(1, "resources/list", json!({}))).await[0];
    assert_eq!(
        list["result"]["resources"],
        json!([{
            "name": "last-log-line-resource",
            "title": "Last Log Line Resource",
            "description": "The last line of the log file",
            "mimeType": "text/plain",
            "annotations": { "audience": ["user"], "priority": 0.7 },
            "uri": "file://resources/last-log-line-resource",
        }])
    );

    let templates = &send(ExampleServer, request(2, "resources/templates/list", json!({}))).await[0];
    assert_eq!(
        templates["result"]["resourceTemplates"][0]["uriTemplate"],
        "file://users/{userId}/files/{fileId}"
    );

    let read = &send(
        ExampleServer,
        request(
            3,
            "resources/read",
            json!({ "uri": "file://resources/last-log-line-resource" }),
        ),
    )
    .await[0];
    assert_eq!(
        read["result"]["contents"],
        json!([{
            "text": "2025-07-02 12:00:00 Error: Something went wrong.",
            "uri": "file://resources/last-log-line-resource",
            "mimeType": "text/plain",
        }])
    );

    let template = &send(
        ExampleServer,
        request(4, "resources/read", json!({ "uri": "file://users/7/files/report" })),
    )
    .await[0];
    let text: Value = serde_json::from_str(template["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        text,
        json!({ "userId": "7", "fileId": "report", "uri": "file://users/7/files/report" })
    );
    assert_eq!(template["result"]["contents"][0]["mimeType"], "application/json");

    let missing = &send(
        ExampleServer,
        request(5, "resources/read", json!({ "uri": "file://nope" })),
    )
    .await[0];
    assert_eq!(
        missing["error"],
        json!({ "code": -32602, "message": "Resource [file://nope] not found.", "data": { "uri": "file://nope" } })
    );
}

#[laravel::test(app = common::create)]
async fn it_lists_and_gets_prompts(_app: Application) {
    let list = &send(ExampleServer, request(1, "prompts/list", json!({}))).await[0];
    assert_eq!(
        list["result"]["prompts"],
        json!([{
            "name": "review-my-code-prompt",
            "title": "Review My Code Prompt",
            "description": "Instructions for how to review my code",
            "arguments": [{ "name": "language", "description": "The language of the code", "required": true }],
        }])
    );

    let messages = send(
        ExampleServer,
        request(
            2,
            "prompts/get",
            json!({ "name": "review-my-code-prompt", "arguments": { "language": "Rust" } }),
        ),
    )
    .await;
    let result = &messages.last().unwrap()["result"];
    assert_eq!(result["description"], "Instructions for how to review my code");
    assert_eq!(
        result["messages"],
        json!([
            { "role": "assistant", "content": { "type": "text", "text": "You are a Rust reviewer." } },
            { "role": "user", "content": { "type": "text", "text": "Review my code." } },
        ])
    );

    let missing = &send(ExampleServer, request(3, "prompts/get", json!({ "name": "nope" }))).await[0];
    assert_eq!(missing["error"]["message"], "Prompt [nope] not found.");
}

#[laravel::test(app = common::create)]
async fn it_completes_prompt_and_template_arguments(_app: Application) {
    let prompt = &send(
        ExampleServer,
        request(
            1,
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": "review-my-code-prompt" },
                "argument": { "name": "language", "value": "p" },
            }),
        ),
    )
    .await[0];
    assert_eq!(
        prompt["result"]["completion"],
        json!({ "values": ["php", "python"], "total": 2, "hasMore": false })
    );

    let template = &send(
        ExampleServer,
        request(
            2,
            "completion/complete",
            json!({
                "ref": { "type": "ref/resource", "uri": "file://users/{userId}/files/{fileId}" },
                "argument": { "name": "userId", "value": "1" },
            }),
        ),
    )
    .await[0];
    assert_eq!(template["result"]["completion"]["values"], json!(["1", "12"]));

    let invalid = &send(
        ExampleServer,
        request(
            3,
            "completion/complete",
            json!({ "ref": { "type": "ref/tool" }, "argument": { "name": "x" } }),
        ),
    )
    .await[0];
    assert_eq!(
        invalid["error"]["message"],
        "Invalid reference type. Expected ref/prompt or ref/resource."
    );

    let without_capability = &send(
        SkillsServer,
        request(4, "completion/complete", json!({ "ref": {}, "argument": {} })),
    )
    .await[0];
    assert_eq!(without_capability["error"]["code"], -32601);
}

#[laravel::test(app = common::create)]
async fn it_acknowledges_subscriptions(_app: Application) {
    let messages = send(ExampleServer, request(9, "subscriptions/listen", json!({}))).await;

    assert_eq!(messages[0]["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(
        messages[0]["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        9
    );
    assert_eq!(
        messages[1]["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        9
    );
}

#[laravel::test(app = common::create)]
async fn it_offers_skills_through_the_extension_and_as_resources(_app: Application) {
    let discover = &send(SkillsServer, request(1, "server/discover", json!({}))).await[0];
    assert!(
        discover["result"]["capabilities"]["extensions"]
            .get("io.modelcontextprotocol/skills")
            .is_some()
    );

    let list = &send(SkillsServer, request(2, "skills/list", json!({}))).await[0];
    let skill = &list["result"]["skills"][0];
    assert_eq!(skill["uri"], "skill://release-checklist/SKILL.md");
    assert_eq!(skill["frontmatter"]["metadata"], json!({ "version": "1.0" }));
    assert_eq!(
        skill["resources"][1]["uri"],
        "skill://release-checklist/references/checklist.md"
    );
    assert!(skill["resources"][0]["digest"].as_str().unwrap().starts_with("sha256:"));

    let read = &send(
        SkillsServer,
        request(
            3,
            "resources/read",
            json!({ "uri": "skill://release-checklist/references/checklist.md" }),
        ),
    )
    .await[0];
    assert!(read["result"]["contents"][0]["text"].as_str().is_some());

    let resources = &send(SkillsServer, request(4, "resources/list", json!({}))).await[0];
    assert_eq!(resources["result"]["resources"][0]["name"], "release-checklist");

    let no_extension = &send(ExampleServer, request(5, "server/discover", json!({}))).await[0];
    assert!(no_extension["result"]["capabilities"].get("extensions").is_none());
}

/// A tool with a name of its own.
struct NumberedTool(usize);

impl Tool for NumberedTool {
    fn name(&self) -> String {
        format!("tool-{}", self.0)
    }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Ok(Response::text("Done").into())
    }
}

/// A server with more tools than the default page, listed on one page.
struct OnePageServer;

impl Server for OnePageServer {
    fn tools(&self, tools: &mut Tools) {
        for number in 0..20 {
            tools.add(NumberedTool(number));
        }
        tools.search(|catalog| {
            catalog
                .add(NumberedTool(20))
                .add(NumberedTool(21))
                .add(NumberedTool(22));
        });
    }

    fn default_pagination_length(&self) -> usize {
        self.max_pagination_length()
    }
}

#[laravel::test(app = common::create)]
async fn it_counts_the_tools_that_a_list_returns(_app: Application) {
    let response = &send(OnePageServer, request(1, "tools/list", json!({}))).await[0];

    let mut tools = Tools::default();
    OnePageServer.tools(&mut tools);

    // The catalog is its two tools, whatever it holds.
    assert_eq!(tools.len(), 22);
    assert_eq!(response["result"]["tools"].as_array().unwrap().len(), tools.len());
    assert!(response["result"].get("nextCursor").is_none());
}

#[test]
fn it_tells_whether_a_server_has_tools() {
    let mut tools = Tools::default();
    assert!(tools.is_empty());
    assert_eq!(tools.len(), 0);

    tools.add(NumberedTool(0));
    assert!(!tools.is_empty());
    assert_eq!(tools.len(), 1);
}

#[laravel::test(app = common::create)]
async fn it_searches_and_executes_a_tool_catalog(_app: Application) {
    let list = &send(SearchServer, request(1, "tools/list", json!({}))).await[0];
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["structured-content-tool", "search_tools", "execute_tools"]);

    let search = &send(
        SearchServer,
        request(
            2,
            "tools/call",
            json!({ "name": "search_tools", "arguments": { "query": "person name" } }),
        ),
    )
    .await[0];
    let payload: Value = serde_json::from_str(search["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["tools"][0]["name"], "say-hi-tool");
    assert_eq!(payload["ok"], true);

    let messages = send(
        SearchServer,
        request(
            3,
            "tools/call",
            json!({ "name": "execute_tools", "arguments": { "calls": [
            { "name": "say-hi-tool", "arguments": { "name": "Ann" } },
            { "name": "nope" },
        ] } }),
        ),
    )
    .await;
    let result = &messages.last().unwrap()["result"];
    assert_eq!(result["isError"], true);
    let payload: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["ok"], false);
    assert_eq!(payload["results"][0]["content"][0]["text"], "Hello, Ann!");
    assert_eq!(
        payload["results"][1]["content"][0]["text"],
        "Tool [nope] was not found in the catalog."
    );
}
