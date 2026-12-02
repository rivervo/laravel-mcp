mod common;

use common::{
    ExampleServer, HiddenTool, LastLogLineResource, ReviewMyCodePrompt, SayHiTool, StreamingTool,
    StructuredContentTool, User, UserFileResource,
};
use laravel::testing::prelude::*;
use laravel_mcp::schema::{JsonSchema, Properties};
use laravel_mcp::server::{Server, Tools};
use laravel_mcp::testing::{Primitive, TestsServer};
use laravel_mcp::{Reply, Request, Response, Tool};
use serde_json::json;

#[laravel::test(app = common::create)]
async fn it_calls_tools_and_asserts_on_their_content(_app: Application) {
    ExampleServer
        .tool(SayHiTool, json!({ "name": "John" }))
        .await
        .assert_ok()
        .assert_see(["Hello, John!"])
        .assert_dont_see(["Goodbye"])
        .assert_name("say-hi-tool")
        .assert_title("Say Hi Tool")
        .assert_description("This tool says hello to a person");

    ExampleServer
        .tool(SayHiTool, json!({}))
        .await
        .assert_has_errors(["The name field is required."]);

    ExampleServer.tool(HiddenTool, json!({})).await.assert_not_registered();
}

#[laravel::test(app = common::create)]
async fn it_asserts_notifications_and_progress(_app: Application) {
    ExampleServer
        .tool(StreamingTool, json!({ "count": 2 }))
        .await
        .assert_notification_count(3)
        .assert_sent_notification("stream/progress", None)
        .assert_sent_progress(2, Some(json!(2)), Some("Done"))
        .assert_see(["Finished streaming 2 messages."]);
}

#[laravel::test(app = common::create)]
async fn it_asserts_structured_content(_app: Application) {
    let response = ExampleServer.tool(StructuredContentTool, json!({})).await;

    response
        .assert_structured_content(json!({ "temperature": 22.5, "conditions": "Sunny" }))
        .assert_exact_structured_content(json!({ "conditions": "Sunny", "temperature": 22.5 }))
        .assert_structured_content_path("temperature", 22.5)
        .assert_structured_content_fragment(json!({ "conditions": "Sunny" }))
        .assert_structured_content_missing_path("humidity")
        .assert_structured_content_count(2, None)
        .assert_structured_content_structure(json!(["temperature", "conditions"]))
        .assert_structured_content_is_object(None);
}

#[laravel::test(app = common::create)]
#[should_panic(expected = "does not match")]
async fn a_wrong_structured_content_fails(_app: Application) {
    ExampleServer
        .tool(StructuredContentTool, json!({}))
        .await
        .assert_structured_content(json!({ "temperature": 1 }));
}

#[laravel::test(app = common::create)]
async fn it_reads_resources_and_gets_prompts(_app: Application) {
    ExampleServer
        .resource(LastLogLineResource, json!({}))
        .await
        .assert_ok()
        .assert_see(["Something went wrong."]);

    ExampleServer
        .resource(UserFileResource, json!({ "userId": 7, "fileId": "a" }))
        .await
        .assert_see([r#""userId":"7""#]);

    ExampleServer
        .prompt(ReviewMyCodePrompt, json!({ "language": "Rust" }))
        .await
        .assert_ok()
        .assert_see(["You are a Rust reviewer.", "Review my code."]);

    ExampleServer
        .completion(Primitive::prompt(&ReviewMyCodePrompt), "language", "py", json!({}))
        .await
        .assert_has_completions(["python"])
        .assert_completion_values(["python"])
        .assert_completion_count(1);
}

#[laravel::test(app = common::create)]
async fn it_lists_primitives(_app: Application) {
    ExampleServer
        .tools()
        .await
        .assert_registered(&["say-hi-tool", "streaming-tool"])
        .assert_not_registered(&["hidden-tool"]);
    ExampleServer
        .resources()
        .await
        .assert_registered(&["last-log-line-resource"]);
    ExampleServer
        .prompts()
        .await
        .assert_registered(&["review-my-code-prompt"]);
}

struct WhoAmITool;

impl Tool for WhoAmITool {
    fn schema(&self, _schema: &JsonSchema) -> Properties {
        Vec::new()
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let user: Option<User> = request.user().await?;

        Ok(Response::text(format!("User {}", user.map_or(0, |user| user.id))).into())
    }
}

struct AuthServer;

impl Server for AuthServer {
    fn tools(&self, tools: &mut Tools) {
        tools.add(WhoAmITool);
    }
}

#[laravel::test(app = common::create)]
async fn it_acts_as_a_user(_app: Application) {
    let user = User { id: 42 };

    AuthServer
        .acting_as(&user)
        .tool(WhoAmITool, json!({}))
        .await
        .assert_see(["User 42"])
        .assert_authenticated()
        .assert_authenticated_as(&user);

    AuthServer
        .tool(WhoAmITool, json!({}))
        .await
        .assert_see(["User 0"])
        .assert_guest();
}
