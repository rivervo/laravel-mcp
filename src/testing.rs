//! Testing servers without a transport: call a tool, prompt, or resource of a server, or list its
//! primitives, and assert on the result.
//!
//! ```no_run
//! use laravel_mcp::testing::TestsServer;
//! # use laravel_mcp::server::{Server, Tools};
//! # use laravel_mcp::{Reply, Request, Response, Tool};
//! # struct WeatherServer;
//! # impl Server for WeatherServer { fn tools(&self, tools: &mut Tools) { tools.add(CurrentWeatherTool); } }
//! # struct CurrentWeatherTool;
//! # impl Tool for CurrentWeatherTool {
//! #     async fn handle(&self, _request: Request) -> laravel::Result<Reply> { Ok(Response::text("Sunny").into()) }
//! # }
//!
//! # async fn test() {
//! WeatherServer
//!     .tool(CurrentWeatherTool, serde_json::json!({ "location": "New York City" }))
//!     .await
//!     .assert_ok()
//!     .assert_see(["Sunny"]);
//! # }
//! ```

use std::sync::Arc;

use laravel::auth::Authenticatable;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::enums::MetaKey;
use crate::json_rpc::{JsonRpcException, JsonRpcRequest, JsonRpcResponse, Object};
use crate::request::Identity;
use crate::server::{MethodResult, Origin, Prompt, Resource, RunningServer, Server, Tool};

/// What a test calls: a tool, prompt, or resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Primitive {
    kind: Kind,
    name: String,
    title: String,
    description: String,
    uri: String,
    uri_template: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tool,
    Prompt,
    Resource,
}

impl Primitive {
    /// A tool.
    pub fn tool<T: Tool>(tool: &T) -> Self {
        Self {
            kind: Kind::Tool,
            name: tool.name(),
            title: tool.title(),
            description: tool.description(),
            uri: String::new(),
            uri_template: None,
        }
    }

    /// A prompt.
    pub fn prompt<P: Prompt>(prompt: &P) -> Self {
        Self {
            kind: Kind::Prompt,
            name: prompt.name(),
            title: prompt.title(),
            description: prompt.description(),
            uri: String::new(),
            uri_template: None,
        }
    }

    /// A resource.
    pub fn resource<R: Resource>(resource: &R) -> Self {
        Self {
            kind: Kind::Resource,
            name: resource.name(),
            title: resource.title(),
            description: resource.description(),
            uri: resource.uri(),
            uri_template: resource.uri_template().map(|template| template.to_string()),
        }
    }

    fn method_call(&self) -> Object {
        let mut call = Map::new();
        match self.kind {
            Kind::Tool | Kind::Prompt => call.insert("name".into(), self.name.clone().into()),
            Kind::Resource => call.insert("uri".into(), self.uri.clone().into()),
        };
        call
    }
}

/// A test of a server, with the client's capabilities and the user it acts as.
pub struct PendingTestResponse {
    server: Arc<dyn Server>,
    client_capabilities: Object,
    identity: Identity,
    acting_id: Option<Value>,
}

impl std::fmt::Debug for PendingTestResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingTestResponse")
            .field("client_capabilities", &self.client_capabilities)
            .finish_non_exhaustive()
    }
}

fn unique_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_micros());

    format!("{nanos:x}{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

impl PendingTestResponse {
    /// A test of a server.
    pub fn new(server: impl Server) -> Self {
        Self {
            server: Arc::new(server),
            client_capabilities: Map::new(),
            identity: Identity::None,
            acting_id: None,
        }
    }

    /// Declare the client's capabilities in each request's `_meta`.
    #[must_use]
    pub fn with_client_capabilities(mut self, capabilities: Value) -> Self {
        self.client_capabilities = match capabilities {
            Value::Object(capabilities) => capabilities,
            _ => Map::new(),
        };
        self
    }

    /// Send the requests as a user, whom [`Request::user`](crate::Request::user) returns.
    #[must_use]
    pub fn acting_as<U: Authenticatable>(mut self, user: &U) -> Self {
        self.acting_id = serde_json::to_value(user.auth_id()).ok();
        self.identity = Identity::User(Arc::new(user.clone()));
        self
    }

    fn origin(&self) -> Origin {
        Origin {
            identity: self.identity.clone(),
            ..Origin::default()
        }
    }

    fn meta(&self) -> Object {
        let mut meta = Map::new();
        meta.insert(
            MetaKey::ClientCapabilities.value().into(),
            Value::Object(self.client_capabilities.clone()),
        );
        meta
    }

    async fn execute(&self, running: &RunningServer, request: &JsonRpcRequest) -> Vec<JsonRpcResponse> {
        let Some(handler) = running.method(&request.method) else {
            return vec![
                JsonRpcException::new(
                    format!("The method [{}] was not found.", request.method),
                    -32601,
                    Some(request.id.clone()),
                )
                .to_json_rpc_response(),
            ];
        };

        let origin = self.origin();
        let context = running.create_context(&origin);
        match running.run_method(&handler, request, context, &origin).await {
            Ok(MethodResult::Response(response)) => vec![response],
            Ok(stream @ MethodResult::Stream(_)) => stream.collect().await,
            Err(error) => match error.downcast_ref::<JsonRpcException>() {
                Some(exception) => vec![exception.to_json_rpc_response()],
                None => panic!("the server failed to answer `{}`: {error}", request.method),
            },
        }
    }

    async fn list(&self, method: &str, key: &str) -> TestListResponse {
        let running = RunningServer::start(self.server.as_ref());
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;

        loop {
            let mut params = Map::new();
            if let Some(cursor) = &cursor {
                params.insert("cursor".into(), cursor.clone().into());
            }
            let request = JsonRpcRequest::new(unique_id(), method, params);
            let responses = self.execute(&running, &request).await;
            let result = responses
                .last()
                .and_then(|response| response.content.get("result"))
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("Invalid {method} response from server."));
            let page = result
                .get(key)
                .and_then(Value::as_array)
                .unwrap_or_else(|| panic!("Invalid {method} response from server."));
            items.extend(page.iter().cloned());

            cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }

        TestListResponse { items }
    }

    /// Every tool the server lists.
    pub async fn tools(self) -> TestListResponse {
        self.list("tools/list", "tools").await
    }

    /// Every resource the server lists.
    pub async fn resources(self) -> TestListResponse {
        self.list("resources/list", "resources").await
    }

    /// Every prompt the server lists.
    pub async fn prompts(self) -> TestListResponse {
        self.list("prompts/list", "prompts").await
    }

    /// Call a tool of the server.
    pub async fn tool<T: Tool>(self, tool: T, arguments: Value) -> TestResponse {
        self.run("tools/call", Primitive::tool(&tool), arguments).await
    }

    /// Get a prompt of the server.
    pub async fn prompt<P: Prompt>(self, prompt: P, arguments: Value) -> TestResponse {
        self.run("prompts/get", Primitive::prompt(&prompt), arguments).await
    }

    /// Read a resource of the server. For a resource template, the arguments fill the template's
    /// variables.
    ///
    /// # Panics
    ///
    /// Panics when a template variable is missing, isn't a scalar, or holds a `/`.
    pub async fn resource<R: Resource>(self, resource: R, arguments: Value) -> TestResponse {
        self.run("resources/read", Primitive::resource(&resource), arguments)
            .await
    }

    /// Ask for completions of a prompt's or resource template's argument.
    pub async fn completion(
        self,
        primitive: Primitive,
        argument: &str,
        value: &str,
        current_arguments: Value,
    ) -> TestResponse {
        let running = RunningServer::start(self.server.as_ref());

        let reference = match primitive.kind {
            Kind::Prompt => json!({ "type": "ref/prompt", "name": primitive.name }),
            Kind::Resource => json!({ "type": "ref/resource", "uri": primitive.uri }),
            Kind::Tool => panic!("Unsupported primitive type for completion."),
        };

        let mut params = Map::new();
        params.insert("ref".into(), reference);
        params.insert("argument".into(), json!({ "name": argument, "value": value }));
        params.insert("context".into(), json!({ "arguments": current_arguments }));
        params.insert("_meta".into(), Value::Object(self.meta()));

        let request = JsonRpcRequest::new(unique_id(), "completion/complete", params);
        let responses = self.execute(&running, &request).await;

        TestResponse::new(primitive, responses, self.acting_id.clone())
    }

    async fn run(self, method: &str, primitive: Primitive, arguments: Value) -> TestResponse {
        let running = RunningServer::start(self.server.as_ref());
        let arguments = match arguments {
            Value::Object(arguments) => arguments,
            _ => Map::new(),
        };

        let mut params = primitive.method_call();
        if method == "resources/read"
            && let Some(template) = &primitive.uri_template
        {
            params.insert("uri".into(), expand_uri_template(template, &arguments).into());
        }
        params.insert("arguments".into(), Value::Object(arguments));

        let id = unique_id();
        let mut meta = self.meta();
        meta.insert("progressToken".into(), id.clone().into());
        params.insert("_meta".into(), Value::Object(meta));

        let request = JsonRpcRequest::new(id, method, params);
        let responses = self.execute(&running, &request).await;

        TestResponse::new(primitive, responses, self.acting_id.clone())
    }
}

fn expand_uri_template(template: &str, variables: &Object) -> String {
    let parsed = crate::UriTemplate::new(template);
    let mut expanded = template.to_owned();

    for name in parsed.variable_names() {
        let value = variables
            .get(&name)
            .unwrap_or_else(|| panic!("Missing value for URI template variable [{name}]."));
        let value = match value {
            Value::String(value) => value.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(value) => if *value { "1" } else { "" }.to_owned(),
            _ => panic!("URI template variable [{name}] must be a scalar or Stringable value."),
        };
        assert!(
            !value.contains('/'),
            "URI template variable [{name}] value must not contain '/'."
        );

        expanded = expanded.replace(&format!("{{{name}}}"), &value);
    }

    expanded
}

/// Testing helpers on every server, as Laravel MCP's static `Server::tool(...)` calls.
pub trait TestsServer: Server + Sized {
    /// A test of the server.
    fn test(self) -> PendingTestResponse {
        PendingTestResponse::new(self)
    }

    /// Declare the client's capabilities.
    fn with_client_capabilities(self, capabilities: Value) -> PendingTestResponse {
        self.test().with_client_capabilities(capabilities)
    }

    /// Act as a user.
    fn acting_as<U: Authenticatable>(self, user: &U) -> PendingTestResponse {
        self.test().acting_as(user)
    }

    /// Call a tool.
    fn tool<T: Tool>(self, tool: T, arguments: Value) -> impl Future<Output = TestResponse> {
        self.test().tool(tool, arguments)
    }

    /// Get a prompt.
    fn prompt<P: Prompt>(self, prompt: P, arguments: Value) -> impl Future<Output = TestResponse> {
        self.test().prompt(prompt, arguments)
    }

    /// Read a resource.
    fn resource<R: Resource>(self, resource: R, arguments: Value) -> impl Future<Output = TestResponse> {
        self.test().resource(resource, arguments)
    }

    /// Ask for completions.
    fn completion(
        self,
        primitive: Primitive,
        argument: &str,
        value: &str,
        current_arguments: Value,
    ) -> impl Future<Output = TestResponse> {
        self.test().completion(primitive, argument, value, current_arguments)
    }

    /// Every tool the server lists.
    fn tools(self) -> impl Future<Output = TestListResponse> {
        self.test().tools()
    }

    /// Every resource the server lists.
    fn resources(self) -> impl Future<Output = TestListResponse> {
        self.test().resources()
    }

    /// Every prompt the server lists.
    fn prompts(self) -> impl Future<Output = TestListResponse> {
        self.test().prompts()
    }
}

impl<S: Server> TestsServer for S {}

/// The items a list method returned, across every page.
#[derive(Debug, Clone)]
pub struct TestListResponse {
    items: Vec<Value>,
}

impl TestListResponse {
    /// The items.
    #[must_use]
    pub fn items(&self) -> &[Value] {
        &self.items
    }

    fn names(&self) -> Vec<&str> {
        self.items
            .iter()
            .filter_map(|item| item.get("name").and_then(Value::as_str))
            .collect()
    }

    /// Assert that the list has primitives with these names.
    #[track_caller]
    pub fn assert_registered(&self, names: &[&str]) -> &Self {
        let listed = self.names();
        for name in names {
            assert!(
                listed.contains(name),
                "The expected primitive [{name}] was not found in the response content."
            );
        }
        self
    }

    /// Assert that the list has no primitives with these names.
    #[track_caller]
    pub fn assert_not_registered(&self, names: &[&str]) -> &Self {
        let listed = self.names();
        for name in names {
            assert!(
                !listed.contains(name),
                "The expected primitive [{name}] was found in the response content."
            );
        }
        self
    }

    /// Print the items.
    pub fn dump(&self) -> &Self {
        eprintln!("{:#?}", self.items);
        self
    }
}

/// The answer to a tool call, prompt, resource read, or completion, with its notifications.
#[derive(Debug, Clone)]
pub struct TestResponse {
    primitive: Primitive,
    response: Value,
    notifications: Vec<Value>,
    acting_id: Option<Value>,
}

/// A value as JSON, the way it would be sent.
fn to_json(value: impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// The values at a "dot" path, where `*` matches every item.
fn json_get(value: &Value, path: &str) -> Option<Value> {
    if path.is_empty() {
        return Some(value.clone());
    }

    let (segment, rest) = path
        .split_once('.')
        .map_or((path, ""), |(segment, rest)| (segment, rest));

    if segment == "*" {
        let items: Vec<&Value> = match value {
            Value::Array(items) => items.iter().collect(),
            Value::Object(map) => map.values().collect(),
            _ => return None,
        };
        let values: Vec<Value> = items.into_iter().filter_map(|item| json_get(item, rest)).collect();
        return Some(Value::Array(values));
    }

    let child = match value {
        Value::Object(map) => map.get(segment)?,
        Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
        _ => return None,
    };

    json_get(child, rest)
}

/// Sort object keys and list items recursively.
fn sort_recursive(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, Value)> =
                map.iter().map(|(key, value)| (key, sort_recursive(value))).collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            Value::Object(entries.into_iter().map(|(key, value)| (key.clone(), value)).collect())
        }
        Value::Array(items) => {
            let mut items: Vec<Value> = items.iter().map(sort_recursive).collect();
            items.sort_by_key(Value::to_string);
            Value::Array(items)
        }
        other => other.clone(),
    }
}

/// Sort object keys recursively, keeping list order.
fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, Value)> = map.iter().map(|(key, value)| (key, sort_keys(value))).collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            Value::Object(entries.into_iter().map(|(key, value)| (key.clone(), value)).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// Whether some object in the value has every key and value of the fragment.
fn has_fragment(value: &Value, fragment: &Map<String, Value>) -> bool {
    match value {
        Value::Object(object) => {
            let matches = fragment.iter().all(|(key, expected)| {
                object
                    .get(key)
                    .is_some_and(|actual| sort_keys(actual) == sort_keys(expected))
            });

            matches || object.values().any(|child| has_fragment(child, fragment))
        }
        Value::Array(items) => items.iter().any(|item| has_fragment(item, fragment)),
        _ => false,
    }
}

/// Assert that the value has a structure: keys, nested structures, and `*` for every item.
#[track_caller]
fn assert_structure(structure: &Value, data: &Value, exact: bool) {
    match structure {
        Value::Array(keys) => {
            if exact && let Value::Object(object) = data {
                let expected: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
                for key in object.keys() {
                    assert!(
                        expected.contains(&key.as_str()),
                        "The structured content has the unexpected key [{key}]."
                    );
                }
            }
            for key in keys {
                let Some(key) = key.as_str() else {
                    continue;
                };
                assert!(
                    data.get(key).is_some(),
                    "The structured content is missing the key [{key}]."
                );
            }
        }
        Value::Object(nested) => {
            if exact && let Value::Object(object) = data {
                for key in object.keys() {
                    assert!(
                        nested.contains_key(key) || nested.contains_key("*"),
                        "The structured content has the unexpected key [{key}]."
                    );
                }
            }
            for (key, inner) in nested {
                if key == "*" {
                    let items: Vec<&Value> = match data {
                        Value::Array(items) => items.iter().collect(),
                        Value::Object(map) => map.values().collect(),
                        _ => panic!("The structured content is not a list where the structure expects one."),
                    };
                    for item in items {
                        assert_structure(inner, item, exact);
                    }
                    continue;
                }
                let child = data
                    .get(key.as_str())
                    .unwrap_or_else(|| panic!("The structured content is missing the key [{key}]."));
                assert_structure(inner, child, exact);
            }
        }
        _ => {}
    }
}

impl TestResponse {
    fn new(primitive: Primitive, responses: Vec<JsonRpcResponse>, acting_id: Option<Value>) -> Self {
        let mut response = Value::Null;
        let mut notifications = Vec::new();
        for message in responses {
            if message.content.contains_key("id") {
                response = message.to_value();
            } else {
                notifications.push(message.to_value());
            }
        }

        Self {
            primitive,
            response,
            notifications,
            acting_id,
        }
    }

    /// The JSON-RPC response.
    #[must_use]
    pub const fn response(&self) -> &Value {
        &self.response
    }

    /// The notifications the answer sent before its result.
    #[must_use]
    pub fn notifications(&self) -> &[Value] {
        &self.notifications
    }

    /// The texts of the result: the tool's content, the prompt's messages, or the resource's
    /// contents.
    #[must_use]
    pub fn content(&self) -> Vec<String> {
        let result = self.response.get("result");
        let texts: Vec<String> = match self.primitive.kind {
            Kind::Tool => result
                .and_then(|result| result.get("content"))
                .and_then(Value::as_array)
                .map(|items| items.iter().map(|item| text_of(item, &["text", "data"])).collect())
                .unwrap_or_default(),
            Kind::Prompt => result
                .and_then(|result| result.get("messages"))
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|message| text_of(message.get("content").unwrap_or(&Value::Null), &["text", "data"]))
                        .collect()
                })
                .unwrap_or_default(),
            Kind::Resource => result
                .and_then(|result| result.get("contents"))
                .and_then(Value::as_array)
                .map(|items| items.iter().map(|item| text_of(item, &["text", "blob"])).collect())
                .unwrap_or_default(),
        };

        unique(texts.into_iter().filter(|text| !text.is_empty()).collect())
    }

    /// The error messages: the content of an error result, or the JSON-RPC error's message.
    #[must_use]
    pub fn errors(&self) -> Vec<String> {
        if self
            .response
            .get("result")
            .and_then(|result| result.get("isError"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return self.content();
        }

        if let Some(error) = self.response.get("error") {
            return vec![
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ];
        }

        Vec::new()
    }

    /// The structured content of a tool's result.
    #[must_use]
    pub fn structured_content(&self) -> Option<Value> {
        self.response
            .get("result")
            .and_then(|result| result.get("structuredContent"))
            .filter(|content| content.is_object() || content.is_array())
            .cloned()
    }

    #[track_caller]
    fn expect_structured_content(&self) -> Value {
        self.structured_content()
            .unwrap_or_else(|| panic!("The response does not contain any structured content."))
    }

    fn seeable(&self) -> Vec<String> {
        let mut seeable = self.content();
        seeable.extend(self.errors());
        unique(seeable.into_iter().filter(|text| !text.is_empty()).collect())
    }

    /// Assert that the response is a JSON-RPC error with this code, and data when given.
    #[track_caller]
    pub fn assert_error_code(&self, code: i64, data: Option<Value>) -> &Self {
        let error = self
            .response
            .get("error")
            .unwrap_or_else(|| panic!("The response is not a JSON-RPC error."));
        assert_eq!(
            error.get("code").and_then(Value::as_i64),
            Some(code),
            "The response does not carry the expected error code."
        );
        if let Some(data) = data {
            assert_eq!(
                error.get("data").cloned().unwrap_or(Value::Null),
                data,
                "The response does not carry the expected error data."
            );
        }
        self
    }

    /// Assert that the content or errors contain each text.
    #[track_caller]
    pub fn assert_see<S: AsRef<str>>(&self, texts: impl IntoIterator<Item = S>) -> &Self {
        let seeable = self.seeable();
        for text in texts {
            let text = text.as_ref();
            assert!(
                seeable.iter().any(|message| message.contains(text)),
                "The expected text [{text}] was not found in the response content."
            );
        }
        self
    }

    /// Assert that the content and errors contain none of the texts.
    #[track_caller]
    pub fn assert_dont_see<S: AsRef<str>>(&self, texts: impl IntoIterator<Item = S>) -> &Self {
        let seeable = self.seeable();
        for text in texts {
            let text = text.as_ref();
            assert!(
                !seeable.iter().any(|message| message.contains(text)),
                "The unexpected text [{text}] was found in the response content."
            );
        }
        self
    }

    /// Assert that the structured content is exactly this value.
    #[track_caller]
    pub fn assert_structured_content(&self, expected: impl Serialize) -> &Self {
        let actual = self.structured_content();
        assert!(
            actual.as_ref() == Some(&to_json(expected)),
            "The expected structured content does not match the actual structured content."
        );
        self
    }

    /// Run assertions on the structured content.
    #[track_caller]
    pub fn assert_structured_content_matches(&self, assertions: impl FnOnce(&Value)) -> &Self {
        assertions(&self.expect_structured_content());
        self
    }

    /// Assert how many items the structured content, or the value at a key, has.
    #[track_caller]
    pub fn assert_structured_content_count(&self, count: usize, key: Option<&str>) -> &Self {
        let actual = self.expect_structured_content();
        let value = json_get(&actual, key.unwrap_or_default()).unwrap_or(Value::Null);
        let length = match &value {
            Value::Array(items) => items.len(),
            Value::Object(map) => map.len(),
            _ => 0,
        };
        assert_eq!(
            length, count,
            "The expected structured content count [{count}] does not match the actual count."
        );
        self
    }

    /// Assert the value at a path of the structured content.
    #[track_caller]
    pub fn assert_structured_content_path(&self, path: &str, expected: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        assert_eq!(
            json_get(&actual, path),
            Some(to_json(expected)),
            "The expected structured content at [{path}] does not match the actual value."
        );
        self
    }

    /// Assert that the value at a path passes a check.
    #[track_caller]
    pub fn assert_structured_content_path_where(&self, path: &str, check: impl FnOnce(&Value) -> bool) -> &Self {
        let actual = self.expect_structured_content();
        let value = json_get(&actual, path).unwrap_or(Value::Null);
        assert!(
            check(&value),
            "The structured content at [{path}] does not pass the given truth test."
        );
        self
    }

    /// Assert the values at several paths.
    #[track_caller]
    pub fn assert_structured_content_paths(&self, paths: &[(&str, Value)]) -> &Self {
        for (path, expected) in paths {
            self.assert_structured_content_path(path, expected);
        }
        self
    }

    /// Assert the value at a path, ignoring the order of lists.
    #[track_caller]
    pub fn assert_structured_content_path_canonicalizing(&self, path: &str, expected: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        let value = json_get(&actual, path).unwrap_or(Value::Null);
        assert_eq!(
            sort_recursive(&value),
            sort_recursive(&to_json(expected)),
            "The expected structured content at [{path}] does not match the actual value."
        );
        self
    }

    /// Assert the values at several paths, ignoring the order of lists.
    #[track_caller]
    pub fn assert_structured_content_paths_canonicalizing(&self, paths: &[(&str, Value)]) -> &Self {
        for (path, expected) in paths {
            self.assert_structured_content_path_canonicalizing(path, expected);
        }
        self
    }

    /// Assert that the structured content is exactly this value, in any key order.
    #[track_caller]
    pub fn assert_exact_structured_content(&self, expected: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        assert_eq!(
            sort_keys(&actual),
            sort_keys(&to_json(expected)),
            "The structured content does not exactly match the expected value."
        );
        self
    }

    /// Assert that the structured content is this value, in any key or list order.
    #[track_caller]
    pub fn assert_similar_structured_content(&self, expected: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        assert_eq!(
            sort_recursive(&actual),
            sort_recursive(&to_json(expected)),
            "The structured content is not similar to the expected value."
        );
        self
    }

    /// Assert that the structured content has each key and value of the fragment.
    #[track_caller]
    pub fn assert_structured_content_fragment(&self, fragment: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        let Value::Object(fragment) = to_json(fragment) else {
            panic!("The fragment must be a JSON object.");
        };
        for (key, value) in &fragment {
            let mut pair = Map::new();
            pair.insert(key.clone(), value.clone());
            assert!(
                has_fragment(&actual, &pair),
                "Unable to find the fragment [{}] in the structured content.",
                Value::Object(pair.clone())
            );
        }
        self
    }

    /// Assert each fragment.
    #[track_caller]
    pub fn assert_structured_content_fragments(&self, fragments: &[Value]) -> &Self {
        for fragment in fragments {
            self.assert_structured_content_fragment(fragment);
        }
        self
    }

    /// Assert that the structured content has none of the fragment's keys and values.
    #[track_caller]
    pub fn assert_structured_content_missing(&self, fragment: impl Serialize, exact: bool) -> &Self {
        if exact {
            return self.assert_structured_content_missing_exact(fragment);
        }

        let actual = self.expect_structured_content();
        let Value::Object(fragment) = to_json(fragment) else {
            panic!("The fragment must be a JSON object.");
        };
        for (key, value) in &fragment {
            let mut pair = Map::new();
            pair.insert(key.clone(), value.clone());
            assert!(
                !has_fragment(&actual, &pair),
                "Found the unexpected fragment [{}] in the structured content.",
                Value::Object(pair.clone())
            );
        }
        self
    }

    /// Assert that no object of the structured content has every key and value of the fragment.
    #[track_caller]
    pub fn assert_structured_content_missing_exact(&self, fragment: impl Serialize) -> &Self {
        let actual = self.expect_structured_content();
        let Value::Object(fragment) = to_json(fragment) else {
            panic!("The fragment must be a JSON object.");
        };
        assert!(
            !has_fragment(&actual, &fragment),
            "Found the unexpected fragment [{}] in the structured content.",
            Value::Object(fragment.clone())
        );
        self
    }

    /// Assert that a path of the structured content has no value.
    #[track_caller]
    pub fn assert_structured_content_missing_path(&self, path: &str) -> &Self {
        let actual = self.expect_structured_content();
        assert!(
            json_get(&actual, path).is_none(),
            "Failed asserting that the structured content does not have the path [{path}]."
        );
        self
    }

    /// Assert that several paths have no value.
    #[track_caller]
    pub fn assert_structured_content_missing_paths(&self, paths: &[&str]) -> &Self {
        for path in paths {
            self.assert_structured_content_missing_path(path);
        }
        self
    }

    /// Assert the structured content's structure: keys, nested structures, and `*` for every
    /// item of a list.
    #[track_caller]
    pub fn assert_structured_content_structure(&self, structure: Value) -> &Self {
        assert_structure(&structure, &self.expect_structured_content(), false);
        self
    }

    /// Assert the structure, failing on keys it doesn't list.
    #[track_caller]
    pub fn assert_exact_structured_content_structure(&self, structure: Value) -> &Self {
        assert_structure(&structure, &self.expect_structured_content(), true);
        self
    }

    /// Assert that the structured content, or the value at a key, is a JSON list.
    #[track_caller]
    pub fn assert_structured_content_is_array(&self, key: Option<&str>) -> &Self {
        let actual = self.expect_structured_content();
        let value = json_get(&actual, key.unwrap_or_default());
        assert!(
            matches!(value, Some(Value::Array(_))),
            "The structured content is not an array."
        );
        self
    }

    /// Assert that the structured content, or the value at a key, is a JSON object.
    #[track_caller]
    pub fn assert_structured_content_is_object(&self, key: Option<&str>) -> &Self {
        let actual = self.expect_structured_content();
        let value = json_get(&actual, key.unwrap_or_default());
        assert!(
            matches!(value, Some(Value::Object(_))),
            "The structured content is not an object."
        );
        self
    }

    /// Assert how many notifications the answer sent.
    #[track_caller]
    pub fn assert_notification_count(&self, count: usize) -> &Self {
        assert_eq!(
            self.notifications.len(),
            count,
            "The expected number of notifications [{count}] does not match the actual count."
        );
        self
    }

    /// Assert that the answer sent a notification, with these parameters when given.
    #[track_caller]
    pub fn assert_sent_notification(&self, method: &str, params: Option<Value>) -> &Self {
        let found = self.notifications.iter().any(|notification| {
            notification.get("method").and_then(Value::as_str) == Some(method)
                && params
                    .as_ref()
                    .is_none_or(|params| notification.get("params") == Some(params))
        });
        assert!(found, "The expected notification [{method}], but it was not found.");
        self
    }

    /// Assert that the answer sent this progress.
    #[track_caller]
    pub fn assert_sent_progress(
        &self,
        progress: impl Into<Value>,
        total: Option<Value>,
        message: Option<&str>,
    ) -> &Self {
        let progress = progress.into();
        let mut expected = Map::new();
        expected.insert("progress".into(), progress.clone());
        if let Some(total) = total {
            expected.insert("total".into(), total);
        }
        if let Some(message) = message {
            expected.insert("message".into(), message.into());
        }

        let found = self.notifications.iter().any(|notification| {
            if notification.get("method").and_then(Value::as_str) != Some("notifications/progress") {
                return false;
            }
            let mut params = notification
                .get("params")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            params.remove("progressToken");
            sort_keys(&Value::Object(params)) == sort_keys(&Value::Object(expected.clone()))
        });
        assert!(found, "The expected progress [{progress}] was not sent.");
        self
    }

    /// Assert the primitive's name.
    #[track_caller]
    pub fn assert_name(&self, name: &str) -> &Self {
        assert_eq!(
            self.primitive.name, name,
            "The expected name [{name}] does not match the actual name [{}].",
            self.primitive.name
        );
        self
    }

    /// Assert the primitive's title.
    #[track_caller]
    pub fn assert_title(&self, title: &str) -> &Self {
        assert_eq!(
            self.primitive.title, title,
            "The expected title [{title}] does not match the actual title [{}].",
            self.primitive.title
        );
        self
    }

    /// Assert the primitive's description.
    #[track_caller]
    pub fn assert_description(&self, description: &str) -> &Self {
        assert_eq!(
            self.primitive.description, description,
            "The expected description [{description}] does not match the actual description [{}].",
            self.primitive.description
        );
        self
    }

    /// Assert that the answer has no errors.
    #[track_caller]
    pub fn assert_ok(&self) -> &Self {
        self.assert_has_no_errors()
    }

    /// Assert that the server doesn't offer the primitive.
    #[track_caller]
    pub fn assert_not_registered(&self) -> &Self {
        let (kind, identifier) = match self.primitive.kind {
            Kind::Tool => ("Tool", &self.primitive.name),
            Kind::Prompt => ("Prompt", &self.primitive.name),
            Kind::Resource => ("Resource", &self.primitive.uri),
        };
        let message = format!("{kind} [{identifier}] not found.");
        assert!(
            self.errors().iter().any(|error| error.contains(&message)),
            "The {} [{identifier}] is registered.",
            kind.to_lowercase()
        );
        self
    }

    /// Assert that the answer has no errors.
    #[track_caller]
    pub fn assert_has_no_errors(&self) -> &Self {
        let errors = self.errors();
        assert!(errors.is_empty(), "The response has errors: {errors:?}");
        self
    }

    /// Assert that the answer has errors, containing these messages when given.
    #[track_caller]
    pub fn assert_has_errors<S: AsRef<str>>(&self, messages: impl IntoIterator<Item = S>) -> &Self {
        let errors = self.errors();
        assert!(!errors.is_empty(), "The response has no errors.");
        for message in messages {
            let message = message.as_ref();
            assert!(
                errors.iter().any(|error| error.contains(message)),
                "The expected error message [{message}] was not found in the response."
            );
        }
        self
    }

    /// Assert that the test acted as a user.
    #[track_caller]
    pub fn assert_authenticated(&self) -> &Self {
        assert!(self.acting_id.is_some(), "The user is not authenticated");
        self
    }

    /// Assert that the test acted as no user.
    #[track_caller]
    pub fn assert_guest(&self) -> &Self {
        assert!(self.acting_id.is_none(), "The user is authenticated");
        self
    }

    /// Assert that the test acted as this user.
    #[track_caller]
    pub fn assert_authenticated_as<U: Authenticatable>(&self, user: &U) -> &Self {
        let expected = self
            .acting_id
            .as_ref()
            .unwrap_or_else(|| panic!("The current user is not authenticated."));
        assert_eq!(
            serde_json::to_value(user.auth_id()).ok().as_ref(),
            Some(expected),
            "The currently authenticated user is not who was expected"
        );
        self
    }

    fn completion_values(&self) -> Vec<String> {
        self.response
            .get("result")
            .and_then(|result| result.get("completion"))
            .and_then(|completion| completion.get("values"))
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// Assert that the answer has completions, including these values.
    #[track_caller]
    pub fn assert_has_completions<S: AsRef<str>>(&self, values: impl IntoIterator<Item = S>) -> &Self {
        assert!(
            self.response
                .get("result")
                .and_then(|result| result.get("completion"))
                .is_some(),
            "No completion data found in response."
        );
        let actual = self.completion_values();
        for value in values {
            let value = value.as_ref();
            assert!(
                actual.iter().any(|actual| actual == value),
                "Expected completion value [{value}] not found."
            );
        }
        self
    }

    /// Assert the completion values, in order.
    #[track_caller]
    pub fn assert_completion_values<S: AsRef<str>>(&self, values: impl IntoIterator<Item = S>) -> &Self {
        let expected: Vec<String> = values.into_iter().map(|value| value.as_ref().to_owned()).collect();
        assert_eq!(
            self.completion_values(),
            expected,
            "Completion values do not match expected values."
        );
        self
    }

    /// Assert how many completion values there are.
    #[track_caller]
    pub fn assert_completion_count(&self, count: usize) -> &Self {
        let values = self.completion_values();
        assert_eq!(
            values.len(),
            count,
            "Expected {count} completions, but got {}",
            values.len()
        );
        self
    }

    /// Print the response.
    pub fn dump(&self) -> &Self {
        eprintln!("{:#}", self.response);
        self
    }

    /// Print the errors.
    pub fn dump_errors(&self) -> &Self {
        eprintln!("{:#?}", self.errors());
        self
    }
}

fn text_of(item: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

fn unique(texts: Vec<String>) -> Vec<String> {
    let mut seen = Vec::new();
    for text in texts {
        if !seen.contains(&text) {
            seen.push(text);
        }
    }
    seen
}
