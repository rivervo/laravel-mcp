//! Tool search: a catalog of tools the model finds with `search_tools` and runs with
//! `execute_tools`, instead of seeing every tool's schema in `tools/list`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::annotations::ToolAnnotations;
use super::methods::{MethodResult, invoke_tool};
use super::primitives::{Tool, ToolRef};
use crate::json_rpc::{JsonRpcRequest, Object};
use crate::request::Request;
use crate::response::{Reply, Response};
use crate::schema::{JsonSchema, Properties};

/// A catalog of tools behind `search_tools` and `execute_tools`.
#[derive(Clone)]
pub struct ToolSearch {
    tools: Vec<ToolRef>,
    max_tool_calls: usize,
    max_output_bytes: usize,
}

impl ToolSearch {
    /// A catalog of the given tools, with the limits from the `mcp` configuration.
    #[must_use]
    pub fn new(tools: Vec<ToolRef>) -> Self {
        let config = crate::config::current();

        Self {
            tools,
            max_tool_calls: config.tool_search_max_tool_calls.max(1),
            max_output_bytes: config.tool_search_max_output_bytes.max(256),
        }
    }

    /// The two tools that expose the catalog.
    #[must_use]
    pub fn tools(&self) -> Vec<ToolRef> {
        let catalog = Arc::new(self.clone());

        vec![
            Arc::new(SearchTools(Arc::clone(&catalog))),
            Arc::new(ExecuteTools(catalog)),
        ]
    }

    fn resolved_tools(&self) -> Result<Vec<ToolRef>, laravel::Error> {
        let mut names: Vec<String> = Vec::new();
        for tool in &self.tools {
            let name = tool.name();
            if names.contains(&name) {
                return Err(laravel::Error::msg(format!(
                    "Duplicate tool name [{name}] in ToolSearch catalog."
                )));
            }
            names.push(name);
        }

        Ok(self.tools.clone())
    }

    /// Search the catalog for tools matching the query, best first. An empty query lists the
    /// catalog.
    ///
    /// # Errors
    ///
    /// Fails when two tools of the catalog share a name.
    pub async fn search(&self, query: &str, limit: usize, request: &Request) -> laravel::Result<Object> {
        let terms = terms(query);

        let mut candidates = Vec::new();
        let mut index = 0;
        for tool in self.resolved_tools()? {
            if !tool.should_register(request).await {
                continue;
            }

            let definition = tool.to_object();
            let schema = definition
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            let name = tool.name().to_lowercase();
            let description = tool.description().to_lowercase();
            let schema_text = schema.to_string().to_lowercase();
            let mut score = if !terms.is_empty() && terms == self::terms(&name) {
                8
            } else {
                0
            };
            for term in &terms {
                score += if name.contains(term.as_str()) { 4 } else { 0 };
                score += if description.contains(term.as_str()) { 2 } else { 0 };
                score += if schema_text.contains(term.as_str()) { 1 } else { 0 };
            }

            let mut entry = Map::new();
            entry.insert("name".into(), tool.name().into());
            entry.insert("description".into(), tool.description().into());
            entry.insert("inputSchema".into(), schema);
            let annotations = tool.annotations();
            if !annotations.is_empty() {
                entry.insert("annotations".into(), Value::Object(annotations));
            }

            if terms.is_empty() || score > 0 {
                candidates.push((index, score, Value::Object(entry)));
            }
            index += 1;
        }

        candidates.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));

        let mut tools = Vec::new();
        let mut has_more = candidates.len() > limit;
        let mut size = output_size(&json!({ "ok": true, "tools": [], "hasMore": false }));

        for (_, _, tool) in candidates.into_iter().take(limit) {
            size += output_size(&tool) + 1;

            if size > self.max_output_bytes {
                if tools.is_empty() {
                    return Ok(self.output_limit_exceeded(0, 0));
                }
                has_more = true;
                break;
            }

            tools.push(tool);
        }

        Ok(object(json!({ "ok": true, "tools": tools, "hasMore": has_more })))
    }

    /// Run the calls in order, stopping at the first error, and answer with the nested tools'
    /// notifications followed by the results.
    ///
    /// # Errors
    ///
    /// Fails when two tools of the catalog share a name.
    pub async fn execute(&self, calls: &[Value], parent: &Request) -> laravel::Result<Vec<Response>> {
        let tools = self.resolved_tools()?;
        let mut results: Vec<Value> = Vec::new();
        let mut responses = Vec::new();
        let mut size = output_size(&json!({ "ok": true, "results": [] }));

        for (index, call) in calls.iter().enumerate() {
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            let arguments = call
                .get("arguments")
                .and_then(crate::json_rpc::as_object)
                .unwrap_or_default();
            let (notifications, result) = self.invoke_tool(&tools, name, arguments, parent, index).await?;
            responses.extend(notifications);

            let mut entry = Map::new();
            entry.insert("name".into(), name.into());
            let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
            for (key, value) in result {
                entry.insert(key, value);
            }
            let entry = Value::Object(entry);
            size += output_size(&entry) + 1;
            results.push(entry);

            if size > self.max_output_bytes {
                responses.push(self.response(&self.output_limit_exceeded(results.len(), index + 1), true));
                return Ok(responses);
            }

            if is_error {
                responses.push(self.response(&object(json!({ "ok": false, "results": results })), true));
                return Ok(responses);
            }
        }

        responses.push(self.response(&object(json!({ "ok": true, "results": results })), false));

        Ok(responses)
    }

    /// A result as JSON text: an error response when `is_error`.
    #[must_use]
    pub fn response(&self, content: &Object, is_error: bool) -> Response {
        let json = Value::Object(content.clone()).to_string();

        if is_error {
            Response::error(json)
        } else {
            Response::text(json)
        }
    }

    async fn invoke_tool(
        &self,
        tools: &[ToolRef],
        name: &str,
        arguments: Object,
        parent: &Request,
        index: usize,
    ) -> laravel::Result<(Vec<Response>, Object)> {
        let mut params = Map::new();
        params.insert("name".into(), name.into());
        params.insert("arguments".into(), Value::Object(arguments));
        let mut meta = parent.meta().cloned().unwrap_or_default();
        meta.remove("progressToken");
        if !meta.is_empty() {
            params.insert("_meta".into(), Value::Object(meta));
        }

        let request = JsonRpcRequest::new(format!("execute-tools:{index}"), "tools/call", params);

        let Some(tool) = tools.iter().find(|tool| tool.name() == name) else {
            return Ok((
                Vec::new(),
                failed_result(&format!("Tool [{name}] was not found in the catalog.")),
            ));
        };

        let mut mcp_request = request.to_request()?;
        mcp_request.identity = parent.identity.clone();

        if !tool.should_register(&mcp_request).await {
            return Ok((Vec::new(), failed_result(&format!("Tool [{name}] is not available."))));
        }

        let messages = match invoke_tool(tool, &request, mcp_request, false).await? {
            MethodResult::Response(response) => vec![response],
            stream @ MethodResult::Stream(_) => stream.collect().await,
        };

        let mut notifications = Vec::new();
        let mut result = None;
        for message in messages {
            if let Some(method) = message.content.get("method").and_then(Value::as_str) {
                let params = message
                    .content
                    .get("params")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                notifications.push(Response::notification(method, params));
                continue;
            }
            result = message.content.get("result").and_then(Value::as_object).cloned();
        }

        Ok((
            notifications,
            result.unwrap_or_else(|| failed_result(&format!("Tool [{name}] returned no result."))),
        ))
    }

    fn output_limit_exceeded(&self, completed: usize, attempted: usize) -> Object {
        object(json!({
            "ok": false,
            "error": {
                "kind": "OutputLimitExceeded",
                "message": format!("The tool output exceeded {} bytes.", self.max_output_bytes),
            },
            "completedToolCalls": completed,
            "attemptedToolCalls": attempted,
        }))
    }
}

fn object(value: Value) -> Object {
    match value {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

fn failed_result(message: &str) -> Object {
    object(json!({ "content": [{ "type": "text", "text": message }], "isError": true }))
}

fn output_size(output: &Value) -> usize {
    output.to_string().len()
}

/// The words of a text, lowercased: runs of letters and numbers.
fn terms(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `search_tools`: finds tools in the catalog.
struct SearchTools(Arc<ToolSearch>);

impl Tool for SearchTools {
    fn name(&self) -> String {
        "search_tools".into()
    }

    fn title(&self) -> String {
        "Search Tools".into()
    }

    fn description(&self) -> String {
        "Search the tools available through execute_tools. Returns exact tool names, descriptions, and complete input schemas. An empty query browses the catalog.".into()
    }

    fn schema(&self, schema: &JsonSchema) -> Properties {
        vec![
            (
                "query".into(),
                schema
                    .string()
                    .max(4096)
                    .description("Search terms. An empty query browses the catalog."),
            ),
            (
                "limit".into(),
                schema
                    .integer()
                    .min(1)
                    .max(50)
                    .description("Maximum results to return. Defaults to 10."),
            ),
        ]
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::new().read_only()
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let mut errors = laravel::validation::InvalidInput::new();
        match request.get("query") {
            None | Some(Value::Null) => {}
            Some(Value::String(query)) if query.chars().count() > 4096 => {
                errors.add("query", "The query field must not be greater than 4096 characters.");
            }
            Some(Value::String(_)) => {}
            Some(_) => {
                errors.add("query", "The query field must be a string.");
            }
        }
        match request.get("limit") {
            None | Some(Value::Null) => {}
            Some(value) => match integer(value) {
                None => {
                    errors.add("limit", "The limit field must be an integer.");
                }
                Some(limit) if !(1..=50).contains(&limit) => {
                    errors.add("limit", "The limit field must be between 1 and 50.");
                }
                Some(_) => {}
            },
        }
        if !errors.is_empty() {
            return Err(errors.into());
        }

        let query = request.string("query").unwrap_or_default();
        let limit = request.get("limit").and_then(integer).unwrap_or(10);
        let result = self
            .0
            .search(&query, usize::try_from(limit).unwrap_or(10), &request)
            .await?;
        let failed = result.get("ok") != Some(&Value::Bool(true));

        Ok(self.0.response(&result, failed).into())
    }
}

/// An integer as Laravel's `integer` rule accepts it: a whole number, or a string of digits.
fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `execute_tools`: runs tools from the catalog.
struct ExecuteTools(Arc<ToolSearch>);

impl Tool for ExecuteTools {
    fn name(&self) -> String {
        "execute_tools".into()
    }

    fn title(&self) -> String {
        "Execute Tools".into()
    }

    fn description(&self) -> String {
        r#"Execute one or more independent catalog tools synchronously in order. Pass {"calls":[{"name":"tool_name","arguments":{"key":"value"}}]} using exact names and arguments returned by search_tools. Execution stops on the first error. If a call depends on a previous result, invoke execute_tools again with a new calls array."#.into()
    }

    fn schema(&self, schema: &JsonSchema) -> Properties {
        vec![(
            "calls".into(),
            schema
                .array()
                .items(
                    schema
                        .object(vec![
                            (
                                "name".into(),
                                schema
                                    .string()
                                    .max(255)
                                    .description("The exact tool name returned by search_tools.")
                                    .required(),
                            ),
                            (
                                "arguments".into(),
                                schema
                                    .object(Vec::new())
                                    .description("Arguments matching the tool input schema."),
                            ),
                        ])
                        .without_additional_properties(),
                )
                .min(1)
                .max(self.0.max_tool_calls)
                .description("Independent tool calls to execute synchronously in order.")
                .required(),
        )]
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::new().open_world()
    }

    async fn handle(&self, request: Request) -> laravel::Result<Reply> {
        let max = self.0.max_tool_calls;
        let mut errors = laravel::validation::InvalidInput::new();

        let calls = match request.get("calls") {
            None | Some(Value::Null) => {
                errors.add("calls", "The calls field is required.");
                Vec::new()
            }
            Some(Value::Array(calls)) => calls.clone(),
            Some(Value::Object(calls)) => calls.values().cloned().collect(),
            Some(_) => {
                errors.add("calls", "The calls field must be an array.");
                Vec::new()
            }
        };

        if let Some(Value::Array(_) | Value::Object(_)) = request.get("calls") {
            if calls.is_empty() {
                errors.add("calls", "The calls field is required.");
            } else if calls.len() > max {
                errors.add("calls", format!("The calls field must not have more than {max} items."));
            }
        }

        for (index, call) in calls.iter().enumerate() {
            let Some(call) = call.as_object() else {
                errors.add(
                    format!("calls.{index}"),
                    format!("The calls.{index} field must be an array."),
                );
                continue;
            };
            if call.keys().any(|key| key != "name" && key != "arguments") {
                errors.add(
                    format!("calls.{index}"),
                    format!("The calls.{index} field must be an array."),
                );
            }
            match call.get("name") {
                None | Some(Value::Null) => {
                    errors.add(
                        format!("calls.{index}.name"),
                        format!("The calls.{index}.name field is required."),
                    );
                }
                Some(Value::String(name)) if name.is_empty() => {
                    errors.add(
                        format!("calls.{index}.name"),
                        format!("The calls.{index}.name field is required."),
                    );
                }
                Some(Value::String(name)) if name.chars().count() > 255 => {
                    errors.add(
                        format!("calls.{index}.name"),
                        format!("The calls.{index}.name field must not be greater than 255 characters."),
                    );
                }
                Some(Value::String(_)) => {}
                Some(_) => {
                    errors.add(
                        format!("calls.{index}.name"),
                        format!("The calls.{index}.name field must be a string."),
                    );
                }
            }
            match call.get("arguments") {
                None | Some(Value::Object(_)) => {}
                Some(Value::Array(arguments)) if arguments.is_empty() => {}
                Some(Value::Array(_)) => {
                    errors.add(
                        format!("calls.{index}.arguments"),
                        "The arguments field must be an object.",
                    );
                }
                Some(_) => {
                    errors.add(
                        format!("calls.{index}.arguments"),
                        format!("The calls.{index}.arguments field must be an array."),
                    );
                }
            }
        }

        if !errors.is_empty() {
            return Err(errors.into());
        }

        if matches!(request.get("calls"), Some(Value::Object(_))) {
            return Err(laravel::validation::InvalidInput::new()
                .with("calls", "The calls field must be a list.")
                .into());
        }

        Ok(Reply::Responses(self.0.execute(&calls, &request).await?))
    }
}
