#![allow(dead_code)]

use laravel::foundation::ApplicationBuilder;
use laravel::stream::try_stream;
use laravel::testing::prelude::*;
use laravel_mcp::schema::{JsonSchema, Properties};
use laravel_mcp::server::{Capabilities, Prompts, Resources, Server, Skills, Tools};
use laravel_mcp::{
    Argument, CompletionResponse, Mcp, McpServiceProvider, Prompt, Reply, Request, Resource, ResourceAnnotations,
    Response, Role, Tool, ToolAnnotations, UriTemplate,
};
use serde_json::{Map, Value, json};

pub fn protocol_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

pub struct SayHiTool;

impl Tool for SayHiTool {
    fn description(&self) -> String {
        "This tool says hello to a person".into()
    }

    fn schema(&self, schema: &JsonSchema) -> Properties {
        vec![(
            "name".into(),
            schema
                .string()
                .description("The name of the person to greet")
                .required(),
        )]
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let mut errors = laravel::validation::InvalidInput::new();
        if !request.filled("name") {
            errors.add("name", "The name field is required.");
            return Err(errors.into());
        }

        Ok(Response::text(format!("Hello, {}!", request.string("name").unwrap_or_default())).into())
    }
}

pub struct SayHiTwiceTool;

impl Tool for SayHiTwiceTool {
    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let name = request.string("name").unwrap_or_default();

        Ok(vec![
            Response::text(format!("Hello, {name}!")),
            Response::text(format!("Hello again, {name}!")),
        ]
        .into())
    }
}

pub struct StreamingTool;

impl Tool for StreamingTool {
    fn description(&self) -> String {
        "A tool that streams multiple responses.".into()
    }

    fn schema(&self, schema: &JsonSchema) -> Properties {
        vec![(
            "count".into(),
            schema.integer().description("Number of messages to stream.").required(),
        )]
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let count = request.integer_or("count", 2);

        Ok(Reply::stream(try_stream! {
            for index in 1..=count {
                let mut params = Map::new();
                params.insert("progress".into(), json!(index as f64 / count as f64 * 100.0));
                params.insert("message".into(), json!(format!("Processing item {index} of {count}")));
                yield Response::notification("stream/progress", params);
            }
            yield Response::progress(count, Some(json!(count)), Some("Done"));
            yield Response::text(format!("Finished streaming {count} messages."));
        }))
    }
}

pub struct StructuredContentTool;

impl Tool for StructuredContentTool {
    fn output_schema(&self, schema: &JsonSchema) -> Properties {
        vec![("temperature".into(), schema.number().required())]
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::new().read_only().is_destructive(false)
    }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Ok(
            Response::structured(json!({ "temperature": 22.5, "conditions": "Sunny" }))
                .with_meta("source", "weather")
                .into(),
        )
    }
}

pub struct FailingTool;

impl Tool for FailingTool {
    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Err(laravel::Error::msg("the database is down"))
    }
}

pub struct HiddenTool;

impl Tool for HiddenTool {
    async fn should_register(&self, _request: &Request) -> bool {
        false
    }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Ok(Response::text("hidden").into())
    }
}

pub struct LastLogLineResource;

impl Resource for LastLogLineResource {
    fn description(&self) -> String {
        "The last line of the log file".into()
    }

    fn annotations(&self) -> ResourceAnnotations {
        ResourceAnnotations::new().audience([Role::User]).priority(0.7)
    }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        Ok(Response::text("2025-07-02 12:00:00 Error: Something went wrong.").into())
    }
}

pub struct UserFileResource;

impl Resource for UserFileResource {
    fn uri_template(&self) -> Option<UriTemplate> {
        Some(UriTemplate::new("file://users/{userId}/files/{fileId}"))
    }

    fn mime_type(&self) -> String {
        "application/json".into()
    }

    async fn complete(
        &self,
        argument: &str,
        _value: &str,
        _context: &Map<String, Value>,
    ) -> Option<CompletionResponse> {
        (argument == "userId").then(|| CompletionResponse::match_items(["1", "12", "2"]))
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        Ok(Response::json(&json!({
            "userId": request.get("userId"),
            "fileId": request.get("fileId"),
            "uri": request.uri(),
        }))?
        .into())
    }
}

pub struct ReviewMyCodePrompt;

impl Prompt for ReviewMyCodePrompt {
    fn description(&self) -> String {
        "Instructions for how to review my code".into()
    }

    fn arguments(&self) -> Vec<Argument> {
        vec![Argument::new("language", "The language of the code").required()]
    }

    async fn complete(
        &self,
        argument: &str,
        _value: &str,
        _context: &Map<String, Value>,
    ) -> Option<CompletionResponse> {
        (argument == "language").then(|| CompletionResponse::match_items(["php", "python", "rust"]))
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let language = request.string("language").unwrap_or_default();

        Ok(vec![
            Response::text(format!("You are a {language} reviewer.")).as_assistant(),
            Response::text("Review my code."),
        ]
        .into())
    }
}

pub struct ExampleServer;

impl Server for ExampleServer {
    fn tools(&self, tools: &mut Tools) {
        tools
            .add(SayHiTool)
            .add(SayHiTwiceTool)
            .add(StreamingTool)
            .add(StructuredContentTool)
            .add(FailingTool)
            .add(HiddenTool);
    }

    fn resources(&self, resources: &mut Resources) {
        resources.add(LastLogLineResource).add(UserFileResource);
    }

    fn prompts(&self, prompts: &mut Prompts) {
        prompts.add(ReviewMyCodePrompt);
    }

    fn capabilities(&self, capabilities: &mut Capabilities) {
        capabilities.add("completions");
    }
}

pub struct SkillsServer;

impl Server for SkillsServer {
    fn skills(&self, skills: &mut Skills) {
        skills.directory(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/skills/release-checklist"
        ));
    }
}

pub struct SearchServer;

impl Server for SearchServer {
    fn tools(&self, tools: &mut Tools) {
        tools.add(StructuredContentTool).search(|catalog| {
            catalog.add(SayHiTool).add(StreamingTool);
        });
    }
}

pub fn routes(mcp: &mut Mcp) {
    mcp.web("/mcp/example", ExampleServer);
    mcp.web("/mcp/protected", ExampleServer)
        .middleware(laravel::auth::Authenticate::via::<NoTokens>());
    mcp.local("example", ExampleServer);
}

/// A guard that authenticates nobody.
pub struct NoTokens;

#[derive(Clone, Debug, serde::Serialize)]
pub struct User {
    pub id: i64,
}

impl laravel::auth::Authenticatable for User {
    type Id = i64;

    fn auth_id(&self) -> i64 {
        self.id
    }

    fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

impl laravel::auth::RequestGuard for NoTokens {
    type User = User;

    async fn user(&self, _request: &mut laravel::http::Request) -> laravel::Result<Option<User>> {
        Ok(None)
    }
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(McpServiceProvider::new().routes(routes));
        })
        .with_services(|services| {
            services.instance(NoTokens);
        })
}

pub fn create() -> Application {
    configure().create()
}
