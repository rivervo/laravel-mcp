//! The JSON-RPC methods a server answers, and the [`Method`] trait for methods of your own.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::future::BoxFuture;
use laravel::stream::{Stream, StreamExt};
use laravel::validation::InvalidInput;
use serde_json::{Map, Value};

use super::completions::CompletionResponse;
use super::context::ServerContext;
use super::mirrored::MirroredParameters;
use super::primitives::{PromptRef, ResourceRef, ToolRef};
use crate::enums::{ErrorCode, MetaKey};
use crate::json_rpc::{HeaderValue, JsonRpcException, JsonRpcRequest, JsonRpcResponse, Object};
use crate::request::Request;
use crate::response::{Content, Reply, Response, ResponseFactory};

/// The messages a streamed answer sends, ending with its result.
pub type MessageStream = Pin<Box<dyn Stream<Item = JsonRpcResponse> + Send>>;

/// What a method answers with: one message, or a stream of notifications that ends with the
/// result.
pub enum MethodResult {
    /// One message.
    Response(JsonRpcResponse),
    /// Several messages, which the HTTP transport sends as server-sent events.
    Stream(MessageStream),
}

impl std::fmt::Debug for MethodResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response(response) => f.debug_tuple("Response").field(response).finish(),
            Self::Stream(_) => f.write_str("Stream(..)"),
        }
    }
}

impl From<JsonRpcResponse> for MethodResult {
    fn from(response: JsonRpcResponse) -> Self {
        Self::Response(response)
    }
}

impl MethodResult {
    /// Every message, in order.
    pub async fn collect(self) -> Vec<JsonRpcResponse> {
        match self {
            Self::Response(response) => vec![response],
            Self::Stream(stream) => stream.collect().await,
        }
    }
}

/// A JSON-RPC method of your own, which a server adds with [`Methods::add`](super::Methods::add).
///
/// ```
/// use laravel_mcp::server::{Method, MethodResult, ServerContext};
/// use laravel_mcp::json_rpc::{JsonRpcRequest, JsonRpcResponse};
/// use serde_json::{Map, json};
///
/// pub struct Echo;
///
/// impl Method for Echo {
///     async fn handle(&self, request: &JsonRpcRequest, _context: &ServerContext) -> laravel::Result<MethodResult> {
///         let mut result = Map::new();
///         result.insert("echo".into(), json!(request.params.get("text")));
///
///         Ok(JsonRpcResponse::result(request.id.clone(), result).into())
///     }
/// }
/// ```
pub trait Method: Send + Sync + 'static {
    /// Answer the request. Return a [`JsonRpcException`] as the error to answer with a JSON-RPC
    /// error; any other error answers with an internal error.
    fn handle(
        &self,
        request: &JsonRpcRequest,
        context: &ServerContext,
    ) -> impl Future<Output = laravel::Result<MethodResult>> + Send;
}

/// A method without its type.
pub trait DynMethod: Send + Sync {
    /// See [`Method::handle`].
    fn handle<'a>(
        &'a self,
        request: &'a JsonRpcRequest,
        context: &'a ServerContext,
    ) -> BoxFuture<'a, laravel::Result<MethodResult>>;
}

impl<M: Method> DynMethod for M {
    fn handle<'a>(
        &'a self,
        request: &'a JsonRpcRequest,
        context: &'a ServerContext,
    ) -> BoxFuture<'a, laravel::Result<MethodResult>> {
        Box::pin(Method::handle(self, request, context))
    }
}

/// The methods Laravel MCP answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    /// `tools/list`.
    ListTools,
    /// `tools/call`.
    CallTool,
    /// `resources/list`.
    ListResources,
    /// `resources/read`.
    ReadResource,
    /// `resources/templates/list`.
    ListResourceTemplates,
    /// `prompts/list`.
    ListPrompts,
    /// `prompts/get`.
    GetPrompt,
    /// `completion/complete`.
    CompletionComplete,
    /// `server/discover`.
    Discover,
    /// `initialize`, for legacy clients.
    Initialize,
    /// `ping`, for legacy clients.
    Ping,
    /// `subscriptions/listen`.
    Listen,
    /// `skills/list`.
    ListSkills,
    /// `skills/get`.
    GetSkill,
}

/// A method's handler: one of Laravel MCP's, or one of your own.
#[derive(Clone)]
pub enum Handler {
    /// One of Laravel MCP's methods.
    Builtin(Builtin),
    /// A method of your own.
    Custom(Arc<dyn DynMethod>),
}

impl Handler {
    pub(crate) async fn handle(
        &self,
        request: &JsonRpcRequest,
        context: &ServerContext,
    ) -> laravel::Result<MethodResult> {
        match self {
            Self::Builtin(builtin) => run_builtin(*builtin, request, context).await,
            Self::Custom(method) => method.handle(request, context).await,
        }
    }
}

fn invalid_params(message: impl Into<String>, request: &JsonRpcRequest) -> laravel::Error {
    JsonRpcException::new(message, ErrorCode::InvalidParams, Some(request.id.clone())).into()
}

/// The label Laravel's validator gives a field: its name with underscores as spaces.
fn label(field: &str) -> String {
    field.replace('_', " ")
}

/// Check the types of parameters the way Laravel's validator does, answering with its messages.
struct Checks<'a> {
    request: &'a JsonRpcRequest,
    errors: Vec<String>,
}

impl<'a> Checks<'a> {
    const fn new(request: &'a JsonRpcRequest) -> Self {
        Self {
            request,
            errors: Vec::new(),
        }
    }

    fn value(&self, path: &str) -> Option<&'a Value> {
        crate::request::data_get(&self.request.params, path)
    }

    /// A nullable string.
    fn string(&mut self, path: &str) -> &mut Self {
        if let Some(value) = self.value(path).filter(|value| !value.is_null() && !value.is_string()) {
            let _ = value;
            self.errors.push(format!("The {} field must be a string.", label(path)));
        }
        self
    }

    /// A string that may be missing but not `null`.
    fn present_string(&mut self, path: &str) -> &mut Self {
        if self.value(path).is_some_and(|value| !value.is_string()) {
            self.errors.push(format!("The {} field must be a string.", label(path)));
        }
        self
    }

    /// A nullable array.
    fn array(&mut self, path: &str) -> &mut Self {
        if self
            .value(path)
            .is_some_and(|value| !value.is_null() && !value.is_array() && !value.is_object())
        {
            self.errors.push(format!("The {} field must be an array.", label(path)));
        }
        self
    }

    /// An array that may be missing but not `null`.
    fn present_array(&mut self, path: &str) -> &mut Self {
        if self
            .value(path)
            .is_some_and(|value| !value.is_array() && !value.is_object())
        {
            self.errors.push(format!("The {} field must be an array.", label(path)));
        }
        self
    }

    /// A nullable strict integer of at least 1.
    fn per_page(&mut self, path: &str) -> &mut Self {
        if let Some(value) = self.value(path).filter(|value| !value.is_null()) {
            match value.as_i64() {
                None => self
                    .errors
                    .push(format!("The {} field must be an integer.", label(path))),
                Some(number) if number < 1 => {
                    self.errors
                        .push(format!("The {} field must be at least 1.", label(path)));
                }
                Some(_) => {}
            }
        }
        self
    }

    fn finish(&self) -> laravel::Result<()> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(invalid_params(self.errors.join(" "), self.request))
        }
    }
}

fn list_checks(request: &JsonRpcRequest) -> laravel::Result<Option<usize>> {
    Checks::new(request).string("cursor").per_page("per_page").finish()?;

    Ok(request
        .get("per_page")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok()))
}

/// Paginate items with an opaque cursor: Base64 JSON holding the offset.
pub(crate) fn paginate(items: Vec<Value>, per_page: usize, cursor: Option<&str>, key: &str) -> Object {
    let offset = cursor.map_or(0, cursor_offset);
    let has_more = items.len() > offset.saturating_add(per_page);
    let page: Vec<Value> = items.into_iter().skip(offset).take(per_page).collect();

    let mut result = Map::new();
    result.insert(key.into(), Value::Array(page));
    if has_more {
        let next = serde_json::json!({ "offset": offset + per_page }).to_string();
        result.insert("nextCursor".into(), BASE64.encode(next).into());
    }
    result
}

fn cursor_offset(cursor: &str) -> usize {
    let Ok(decoded) = BASE64.decode(cursor) else {
        return 0;
    };
    let Ok(Value::Object(data)) = serde_json::from_slice::<Value>(&decoded) else {
        return 0;
    };

    match data.get("offset") {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .map_or(0, |offset| usize::try_from(offset.max(0)).unwrap_or(0)),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .map_or(0, |offset| usize::try_from(offset.max(0)).unwrap_or(0)),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

async fn run_builtin(
    builtin: Builtin,
    request: &JsonRpcRequest,
    context: &ServerContext,
) -> laravel::Result<MethodResult> {
    match builtin {
        Builtin::ListTools => {
            let per_page = list_checks(request)?;
            let tools = context.tools().await?;
            let items = tools.iter().map(|tool| Value::Object(tool.to_object())).collect();
            Ok(JsonRpcResponse::result(
                request.id.clone(),
                paginate(items, context.per_page(per_page), request.cursor(), "tools"),
            )
            .into())
        }
        Builtin::ListResources => {
            let per_page = list_checks(request)?;
            let mut items: Vec<Value> = context
                .resources()
                .await
                .iter()
                .map(|resource| Value::Object(resource.to_object(context.server_url())))
                .collect();
            for skill in context.skills().await {
                if let Ok(resource) = skill.resource("SKILL.md") {
                    items.push(Value::Object(super::primitives::resource_definition(
                        &resource,
                        context.server_url(),
                    )));
                }
            }
            Ok(JsonRpcResponse::result(
                request.id.clone(),
                paginate(items, context.per_page(per_page), request.cursor(), "resources"),
            )
            .into())
        }
        Builtin::ListResourceTemplates => {
            let per_page = list_checks(request)?;
            let items = context
                .resource_templates()
                .await
                .iter()
                .map(|resource| Value::Object(resource.to_object(context.server_url())))
                .collect();
            Ok(JsonRpcResponse::result(
                request.id.clone(),
                paginate(items, context.per_page(per_page), request.cursor(), "resourceTemplates"),
            )
            .into())
        }
        Builtin::ListPrompts => {
            let per_page = list_checks(request)?;
            let items = context
                .prompts()
                .await
                .iter()
                .map(|prompt| Value::Object(prompt.to_object()))
                .collect();
            Ok(JsonRpcResponse::result(
                request.id.clone(),
                paginate(items, context.per_page(per_page), request.cursor(), "prompts"),
            )
            .into())
        }
        Builtin::ListSkills => {
            let per_page = list_checks(request)?;
            let mut items = Vec::new();
            for skill in context.skills().await {
                items.push(Value::Object(skill.to_object()?));
            }
            Ok(JsonRpcResponse::result(
                request.id.clone(),
                paginate(items, context.per_page(per_page), request.cursor(), "skills"),
            )
            .into())
        }
        Builtin::GetSkill => {
            Checks::new(request).string("uri").finish()?;
            let uri = request.get("uri").and_then(Value::as_str);
            let skill = match uri {
                Some(uri) => context
                    .skills()
                    .await
                    .into_iter()
                    .find(|skill| skill.uri().is_ok_and(|candidate| candidate == uri)),
                None => None,
            };
            let Some(skill) = skill else {
                return Err(invalid_params(
                    "The [uri] parameter must be the URI of a registered skill.",
                    request,
                ));
            };
            let mut result = Map::new();
            result.insert("skill".into(), Value::Object(skill.to_object()?));
            Ok(JsonRpcResponse::result(request.id.clone(), result).into())
        }
        Builtin::CallTool => call_tool(request, context).await,
        Builtin::ReadResource => read_resource(request, context).await,
        Builtin::GetPrompt => get_prompt(request, context).await,
        Builtin::CompletionComplete => complete(request, context).await,
        Builtin::Discover => {
            let mut result = Map::new();
            result.insert(
                "supportedVersions".into(),
                context.supported_protocol_versions.clone().into(),
            );
            result.insert("capabilities".into(), context.capabilities_value());
            result.insert("instructions".into(), context.instructions.clone().into());
            Ok(JsonRpcResponse::result(request.id.clone(), result).into())
        }
        Builtin::Initialize => {
            let supported = crate::enums::ProtocolVersion::initialize_supported();
            let requested = request.params.get("protocolVersion").and_then(Value::as_str);
            let version = requested
                .filter(|requested| supported.iter().any(|version| version == requested))
                .map_or_else(|| supported[0].clone(), str::to_owned);

            let mut result = Map::new();
            result.insert("protocolVersion".into(), version.into());
            result.insert("capabilities".into(), context.capabilities_value());
            result.insert("serverInfo".into(), context.implementation.to_value());
            result.insert("instructions".into(), context.instructions.clone().into());
            Ok(JsonRpcResponse::result(request.id.clone(), result).into())
        }
        Builtin::Ping => Ok(JsonRpcResponse::result(request.id.clone(), Map::new()).into()),
        Builtin::Listen => {
            let mut meta = Map::new();
            meta.insert(MetaKey::SubscriptionId.value().into(), request.id.clone());

            let mut params = Map::new();
            params.insert("_meta".into(), Value::Object(meta.clone()));
            params.insert("notifications".into(), Value::Object(Map::new()));
            let acknowledged = JsonRpcResponse::notification("notifications/subscriptions/acknowledged", params);

            let mut result = Map::new();
            result.insert("_meta".into(), Value::Object(meta));
            let result = JsonRpcResponse::result(request.id.clone(), result);

            Ok(MethodResult::Stream(Box::pin(laravel::stream::iter([
                acknowledged,
                result,
            ]))))
        }
    }
}

async fn call_tool(request: &JsonRpcRequest, context: &ServerContext) -> laravel::Result<MethodResult> {
    Checks::new(request).string("name").finish()?;

    let Some(name) = request.get("name").and_then(Value::as_str) else {
        return Err(invalid_params("Missing [name] parameter.", request));
    };

    let tool = context
        .tools()
        .await?
        .into_iter()
        .find(|tool| tool.name() == name)
        .ok_or_else(|| invalid_params(format!("Tool [{name}] not found."), request))?;

    if let Some(headers) = &context.headers {
        validate_mirrored_headers(&tool, request, headers)?;
    }

    invoke_tool(&tool, request, context.request().clone(), true).await
}

fn validate_mirrored_headers(
    tool: &ToolRef,
    request: &JsonRpcRequest,
    headers: &laravel::http::HeaderMap,
) -> laravel::Result<()> {
    let definition = tool.to_object();
    let schema = definition
        .get("inputSchema")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let arguments = request
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    for parameter in MirroredParameters::from_schema(&schema)?.all() {
        let header_name = parameter.header();
        let raw = headers
            .get(header_name.as_str())
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .unwrap_or_default();
        let header = raw.trim_matches([' ', '\t']).to_owned();
        let value = parameter.path.value_in(&arguments).filter(|value| !value.is_null());

        let mismatch = match value {
            None if header.is_empty() => None,
            None => Some(format!(
                "The [{header_name}] header is present but the request body has no [{}] argument.",
                parameter.path
            )),
            Some(_) if header.is_empty() => Some(format!("The [{header_name}] header is required.")),
            Some(_) if !HeaderValue::is_safe(&header) => {
                Some(format!("The [{header_name}] header value contains invalid characters."))
            }
            Some(value) if parameter.kind.stringify(value).is_none() => Some(format!(
                "The [{}] argument is not a valid [{}].",
                parameter.path,
                parameter.kind.value()
            )),
            Some(value) if !parameter.kind.matches(&header, value) => Some(format!(
                "The [{header_name}] header value does not match the request body value at [{}].",
                parameter.path
            )),
            Some(_) => None,
        };

        if let Some(mismatch) = mismatch {
            return Err(JsonRpcException::new(
                format!("Header mismatch: {mismatch}"),
                ErrorCode::HeaderMismatch,
                Some(request.id.clone()),
            )
            .into());
        }
    }

    Ok(())
}

/// Run a tool for a `tools/call` request. `mirror_structured_content` keeps the text copy of
/// structured content in the result's `content`.
pub(crate) async fn invoke_tool(
    tool: &ToolRef,
    request: &JsonRpcRequest,
    mcp_request: Request,
    mirror_structured_content: bool,
) -> laravel::Result<MethodResult> {
    let responder = Responder::new(
        request,
        Target::Tool {
            mirror: mirror_structured_content,
        },
        true,
    );
    let reply = responder.call_handler(tool.handle(mcp_request).await);

    responder.respond(reply)
}

async fn get_prompt(request: &JsonRpcRequest, context: &ServerContext) -> laravel::Result<MethodResult> {
    Checks::new(request).string("name").finish()?;

    let prompt = resolve_prompt(request.get("name").and_then(Value::as_str), context)
        .await
        .map_err(|message| invalid_params(message, request))?;

    let responder = Responder::new(
        request,
        Target::Prompt {
            description: prompt.description(),
        },
        false,
    );
    let reply = responder.call_handler(prompt.handle(context.request().clone()).await);

    responder.respond(reply)
}

async fn read_resource(request: &JsonRpcRequest, context: &ServerContext) -> laravel::Result<MethodResult> {
    Checks::new(request).string("uri").finish()?;

    let uri = request.get("uri").and_then(Value::as_str);
    let resource = match resolve_resource(uri, context).await {
        Ok(resource) => resource,
        Err(message) => {
            let mut error = JsonRpcException::new(message, ErrorCode::InvalidParams, Some(request.id.clone()));
            if let Some(uri) = uri.filter(|uri| !uri.is_empty()) {
                error = error.with_data(serde_json::json!({ "uri": uri }));
            }
            return Err(error.into());
        }
    };
    let uri = uri.unwrap_or_default().to_owned();

    let mut mcp_request = context.request().clone();
    mcp_request.set_uri(Some(uri.clone()));
    if let Some(template) = resource.uri_template()
        && let Ok(Some(variables)) = template.matches(&uri)
    {
        mcp_request.merge(variables);
    }

    let app = resource.app();
    if let Some(app) = &app
        && laravel::context::Context::current().is_some()
    {
        laravel::view::share("mcp_library_scripts", app.library_scripts());
    }

    let responder = Responder::new(
        request,
        Target::Resource {
            uri,
            mime_type: resource.mime_type(),
            ui: app
                .map(|app| app.resolve(context.server_url()))
                .filter(|ui| !ui.is_empty()),
        },
        false,
    );
    let reply = responder.call_handler(resource.handle(mcp_request).await);

    responder.respond(reply)
}

/// Find a prompt by name, or the message to answer with.
pub(crate) async fn resolve_prompt(name: Option<&str>, context: &ServerContext) -> Result<PromptRef, String> {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return Err("Missing [name] parameter.".into());
    };

    context
        .prompts()
        .await
        .into_iter()
        .find(|prompt| prompt.name() == name)
        .ok_or_else(|| format!("Prompt [{name}] not found."))
}

/// Find a resource by URI: a resource with that URI, then a template that matches it, then a
/// skill's file. Otherwise, the message to answer with.
pub(crate) async fn resolve_resource(uri: Option<&str>, context: &ServerContext) -> Result<ResourceRef, String> {
    let Some(uri) = uri.filter(|uri| !uri.is_empty()) else {
        return Err("Missing [uri] parameter.".into());
    };

    if let Some(resource) = context
        .resources()
        .await
        .into_iter()
        .find(|resource| resource.uri() == uri)
    {
        return Ok(resource);
    }

    for template in context.resource_templates().await {
        let Some(uri_template) = template.uri_template() else {
            continue;
        };
        if uri_template.to_string() == uri {
            return Ok(template);
        }
        match uri_template.matches(uri) {
            Ok(Some(_)) => return Ok(template),
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    if let Some(resource) = context.skill_resource(uri).await {
        return Ok(Arc::new(resource));
    }

    Err(format!("Resource [{uri}] not found."))
}

enum Completable {
    Prompt(PromptRef),
    Resource(ResourceRef),
}

impl Completable {
    async fn complete(&self, argument: &str, value: &str, context: &Object) -> Option<CompletionResponse> {
        match self {
            Self::Prompt(prompt) => prompt.complete(argument, value, context).await,
            Self::Resource(resource) => resource.complete(argument, value, context).await,
        }
    }
}

fn completion_result(request: &JsonRpcRequest, completion: &CompletionResponse) -> MethodResult {
    let mut result = Map::new();
    result.insert("completion".into(), Value::Object(completion.to_object()));

    JsonRpcResponse::result(request.id.clone(), result).into()
}

async fn complete(request: &JsonRpcRequest, context: &ServerContext) -> laravel::Result<MethodResult> {
    if !context.has_capability(super::CAPABILITY_COMPLETIONS) {
        return Err(JsonRpcException::new(
            "Server does not support completions capability.",
            -32601,
            Some(request.id.clone()),
        )
        .into());
    }

    let mut checks = Checks::new(request);
    checks
        .array("ref")
        .string("ref.name")
        .string("ref.uri")
        .array("argument")
        .string("argument.name")
        .present_string("argument.value")
        .array("context")
        .present_array("context.arguments");
    if let Some(Value::Object(arguments)) = checks.value("context.arguments") {
        for (key, value) in arguments {
            if !value.is_string() {
                checks
                    .errors
                    .push(format!("The context.arguments.{key} field must be a string."));
            }
        }
    }
    if let Some(Value::Array(arguments)) = checks.value("context.arguments") {
        for (index, value) in arguments.iter().enumerate() {
            if !value.is_string() {
                checks
                    .errors
                    .push(format!("The context.arguments.{index} field must be a string."));
            }
        }
    }
    checks.finish()?;

    let (Some(reference), Some(argument)) = (request.get("ref"), request.get("argument")) else {
        return Err(invalid_params("Missing required parameters: ref and argument", request));
    };

    let primitive = match reference.get("type").and_then(Value::as_str) {
        Some("ref/prompt") => resolve_prompt(reference.get("name").and_then(Value::as_str), context)
            .await
            .map(Completable::Prompt),
        Some("ref/resource") => resolve_resource(reference.get("uri").and_then(Value::as_str), context)
            .await
            .map(Completable::Resource),
        _ => Err("Invalid reference type. Expected ref/prompt or ref/resource.".to_owned()),
    }
    .map_err(|message| invalid_params(message, request))?;

    let value = argument.get("value").and_then(Value::as_str).unwrap_or_default();
    let arguments: Object = request
        .get("context")
        .and_then(|context| context.get("arguments"))
        .and_then(crate::json_rpc::as_object)
        .unwrap_or_default();

    let Some(name) = argument.get("name").and_then(Value::as_str) else {
        // A primitive without completions answers with none, whatever the argument...
        if primitive.complete("", value, &arguments).await.is_none() {
            return Ok(completion_result(request, &CompletionResponse::empty()));
        }

        return Err(invalid_params("Missing argument name.", request));
    };

    let completion = primitive
        .complete(name, value, &arguments)
        .await
        .map_or_else(CompletionResponse::empty, |completion| completion.resolve(value));

    Ok(completion_result(request, &completion))
}

/// What a response serializes into.
#[derive(Clone)]
enum Target {
    Tool {
        mirror: bool,
    },
    Prompt {
        description: String,
    },
    Resource {
        uri: String,
        mime_type: String,
        ui: Option<Object>,
    },
}

/// Turns a handler's answer into JSON-RPC messages, as Laravel MCP's `InteractsWithResponses`
/// does.
#[derive(Clone)]
struct Responder {
    id: Value,
    progress_token: Option<Value>,
    target: Target,
    /// Whether errors answer as an error result rather than a JSON-RPC error, as for tools.
    errable: bool,
}

impl Responder {
    fn new(request: &JsonRpcRequest, target: Target, errable: bool) -> Self {
        let progress_token = request
            .meta()
            .and_then(|meta| meta.get("progressToken"))
            .filter(|token| crate::json_rpc::is_id(token))
            .cloned();

        Self {
            id: request.id.clone(),
            progress_token,
            target,
            errable,
        }
    }

    fn call_handler(&self, result: laravel::Result<Reply>) -> laravel::Result<Reply> {
        match result {
            Ok(reply) => Ok(reply),
            Err(error) if self.errable => Ok(Reply::Response(to_error_response(&error))),
            Err(error) => Err(self.to_json_rpc_exception(&error).into()),
        }
    }

    fn to_json_rpc_exception(&self, error: &laravel::Error) -> JsonRpcException {
        if let Some(invalid) = invalid_input(error) {
            return JsonRpcException::new(validation_message(&invalid), -32602, Some(self.id.clone()));
        }

        JsonRpcException::new(to_error_message(error), -32603, Some(self.id.clone()))
    }

    fn respond(self, reply: laravel::Result<Reply>) -> laravel::Result<MethodResult> {
        match reply? {
            Reply::Response(response) => Ok(self.to_json_rpc_response(vec![Reply::Response(response)])?.into()),
            Reply::Factory(factory) => Ok(self.to_json_rpc_response(vec![Reply::Factory(factory)])?.into()),
            Reply::Responses(responses) => {
                let items = laravel::stream::iter(responses.into_iter().map(|response| Ok(Reply::Response(response))));
                Ok(MethodResult::Stream(self.stream(Box::pin(items))))
            }
            Reply::Stream(stream) => Ok(MethodResult::Stream(self.stream(stream))),
        }
    }

    fn stream(self, mut replies: crate::response::ReplyStream) -> MessageStream {
        Box::pin(laravel::stream::stream! {
            let mut pending: Vec<Reply> = Vec::new();

            while let Some(item) = replies.next().await {
                match item {
                    Ok(Reply::Response(response)) if response.is_notification() => {
                        if let Some(notification) = self.notification(&response) {
                            yield notification;
                        }
                    }
                    Ok(reply) => pending.push(reply),
                    Err(error) => {
                        let message = if self.errable {
                            self.to_json_rpc_response(vec![Reply::Response(to_error_response(&error))])
                        } else {
                            Err(self.to_json_rpc_exception(&error).into())
                        };
                        yield self.message_or_error(message);
                        return;
                    }
                }
            }

            yield self.message_or_error(self.to_json_rpc_response(pending));
        })
    }

    fn message_or_error(&self, message: laravel::Result<JsonRpcResponse>) -> JsonRpcResponse {
        match message {
            Ok(message) => message,
            Err(error) => error_response(Some(self.id.clone()), &error),
        }
    }

    fn notification(&self, response: &Response) -> Option<JsonRpcResponse> {
        let Value::Object(notification) = response.content().to_value() else {
            return None;
        };
        let method = notification.get("method")?.as_str()?.to_owned();
        let mut params = notification.get("params")?.as_object()?.clone();

        if method == "notifications/progress" {
            let token = self.progress_token.clone()?;
            params.remove("progressToken");
            let mut with_token = Map::new();
            with_token.insert("progressToken".into(), token);
            with_token.extend(params);
            params = with_token;
        }

        Some(JsonRpcResponse::notification(method, params))
    }

    fn to_json_rpc_response(&self, pending: Vec<Reply>) -> laravel::Result<JsonRpcResponse> {
        let factory = to_response_factory(pending)?;

        if !self.errable
            && let Some(error) = factory.responses().iter().find(|response| response.is_error())
        {
            return Err(JsonRpcException::new(error.content().to_string(), -32603, Some(self.id.clone())).into());
        }

        Ok(JsonRpcResponse::result(self.id.clone(), self.serialize(&factory)?))
    }

    fn serialize(&self, factory: &ResponseFactory) -> laravel::Result<Object> {
        match &self.target {
            Target::Tool { mirror } => {
                let mut content = Vec::new();
                for response in factory.responses() {
                    if !mirror && matches!(response.content(), Content::StructuredText(_)) {
                        continue;
                    }
                    content.push(response.content().to_tool()?);
                }
                let mut result = Map::new();
                result.insert("content".into(), Value::Array(content));
                result.insert(
                    "isError".into(),
                    factory.responses().iter().any(Response::is_error).into(),
                );

                Ok(factory.merge_structured_content(factory.merge_meta(result)))
            }
            Target::Prompt { description } => {
                let mut messages = Vec::new();
                for response in factory.responses() {
                    let mut message = Map::new();
                    message.insert("role".into(), response.role().value().into());
                    message.insert("content".into(), response.content().to_prompt()?);
                    messages.push(Value::Object(message));
                }
                let mut result = Map::new();
                result.insert("description".into(), description.clone().into());
                result.insert("messages".into(), Value::Array(messages));

                Ok(factory.merge_meta(result))
            }
            Target::Resource { uri, mime_type, ui } => {
                let mut contents = Vec::new();
                for response in factory.responses() {
                    let mut content = match response.content().to_resource(uri, mime_type)? {
                        Value::Object(content) => content,
                        _ => Map::new(),
                    };
                    content.insert("uri".into(), uri.clone().into());
                    if let Some(ui) = ui {
                        let meta = content.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
                        if let Value::Object(meta) = meta {
                            meta.insert("ui".into(), Value::Object(ui.clone()));
                        }
                    }
                    contents.push(Value::Object(content));
                }
                let mut result = Map::new();
                result.insert("contents".into(), Value::Array(contents));

                Ok(factory.merge_meta(result))
            }
        }
    }
}

/// Collect pending answers into one factory, as Laravel MCP's `toResponseFactory` does.
fn to_response_factory(mut pending: Vec<Reply>) -> laravel::Result<ResponseFactory> {
    if pending.len() == 1 {
        return match pending.remove(0) {
            Reply::Factory(factory) => Ok(factory),
            Reply::Response(response) => Ok(ResponseFactory::new(vec![response])),
            Reply::Responses(responses) => Ok(ResponseFactory::new(responses)),
            Reply::Stream(_) => Err(laravel::Error::msg("Response must be a Response instance or string")),
        };
    }

    let mut responses = Vec::new();
    for reply in pending {
        match reply {
            Reply::Response(response) => responses.push(response),
            _ => return Err(laravel::Error::msg("Response must be a Response instance or string")),
        }
    }

    Ok(ResponseFactory::new(responses))
}

/// The validation errors an error holds, if it's a validation error.
pub(crate) fn invalid_input(error: &laravel::Error) -> Option<InvalidInput> {
    error.downcast_ref::<InvalidInput>().cloned()
}

/// Every message of validation errors, joined by spaces.
pub(crate) fn validation_message(invalid: &InvalidInput) -> String {
    let messages: Vec<&str> = invalid.errors().values().flatten().map(String::as_str).collect();

    if messages.is_empty() {
        return "The given data was invalid.".to_owned();
    }

    messages.join(" ")
}

/// The error response a tool answers with when its handler fails.
pub(crate) fn to_error_response(error: &laravel::Error) -> Response {
    if let Some(invalid) = invalid_input(error) {
        return Response::error(validation_message(&invalid));
    }

    let status = error.status().as_u16();
    if status == 401 || status == 403 {
        return Response::error(error.to_string());
    }

    Response::error(to_error_message(error))
}

/// The error's message in debug mode. Otherwise, the error is reported and the message is
/// generic.
pub(crate) fn to_error_message(error: &laravel::Error) -> String {
    if crate::config::debug() {
        return error.to_string();
    }

    laravel::report(error.clone());

    "An internal server error occurred.".to_owned()
}

/// The JSON-RPC error for an error: its own for a [`JsonRpcException`], or an internal error.
pub(crate) fn error_response(id: Option<Value>, error: &laravel::Error) -> JsonRpcResponse {
    if let Some(exception) = error.downcast_ref::<JsonRpcException>() {
        return exception.to_json_rpc_response();
    }

    laravel::report(error.clone());

    let message = if crate::config::debug() {
        error.to_string()
    } else {
        "Something went wrong while processing the request.".to_owned()
    };

    JsonRpcResponse::error(id, ErrorCode::InternalError, message, None)
}
