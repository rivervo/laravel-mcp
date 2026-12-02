use laravel_mcp::json_rpc::HeaderValue;
use laravel_mcp::schema::JsonSchema;
use laravel_mcp::server::mirrored::MirroredParameters;
use laravel_mcp::{CompletionResponse, JsonRpcRequest, Response, UriTemplate};
use serde_json::{Map, json};

#[test]
fn json_schema_serializes_like_illuminate_json_schema() {
    let schema = JsonSchema.object(vec![
        (
            "name".into(),
            JsonSchema.string().min(1).max(10).description("Name").required(),
        ),
        ("age".into(), JsonSchema.integer().min(0).nullable()),
        ("tags".into(), JsonSchema.array().items(JsonSchema.string()).unique()),
        ("kind".into(), JsonSchema.union(["string", "integer", "null"])),
        ("units".into(), JsonSchema.string().enum_values(["c", "f"]).default("c")),
    ]);

    assert_eq!(
        schema.to_value(),
        json!({
            "properties": {
                "name": { "description": "Name", "minLength": 1, "maxLength": 10, "type": "string" },
                "age": { "minimum": 0, "type": ["integer", "null"] },
                "tags": { "items": { "type": "string" }, "uniqueItems": true, "type": "array" },
                "kind": { "type": ["string", "integer", "null"] },
                "units": { "default": "c", "enum": ["c", "f"], "type": "string" },
            },
            "type": "object",
            "required": ["name"],
        })
    );
}

#[test]
fn uri_templates_match_one_segment_per_variable() {
    let template = UriTemplate::new("file://users/{userId}/files/{fileId}");

    assert_eq!(
        template.matches("file://users/1/files/2").unwrap().unwrap(),
        json!({ "userId": "1", "fileId": "2" }).as_object().unwrap().clone()
    );
    assert!(template.matches("file://users/1/2/files/3").unwrap().is_none());
    assert!(UriTemplate::try_new("file://users").is_err());
    assert_eq!(template.variable_names(), ["userId", "fileId"]);
}

#[test]
fn json_rpc_requests_validate_their_members() {
    let parse = |value: serde_json::Value| JsonRpcRequest::from_object(value.as_object().unwrap());

    assert_eq!(
        parse(json!({ "id": 1, "method": "x" })).unwrap_err().message(),
        "Invalid Request: The [jsonrpc] member must be exactly [2.0]."
    );
    assert_eq!(
        parse(json!({ "jsonrpc": "2.0", "id": 1.5, "method": "x" }))
            .unwrap_err()
            .code(),
        -32600
    );
    assert_eq!(
        parse(json!({ "jsonrpc": "2.0", "id": 1, "method": "x", "params": [1] }))
            .unwrap_err()
            .code(),
        -32602
    );
    let request =
        parse(json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": { "name": "echo" } })).unwrap();
    assert!(request.is_legacy());
    assert_eq!(request.name(), Some("echo"));
}

#[test]
fn header_values_use_base64_when_needed() {
    assert_eq!(HeaderValue::new("us-west1").to_string(), "us-west1");
    assert_eq!(
        HeaderValue::new("Hello, 世界").to_string(),
        "=?base64?SGVsbG8sIOS4lueVjA==?="
    );
    assert_eq!(
        HeaderValue::from_header("=?base64?SGVsbG8sIOS4lueVjA==?=").value,
        "Hello, 世界"
    );
    assert_eq!(
        HeaderValue::from_header("=?base64?SGVsbG8?=").value,
        "=?base64?SGVsbG8?="
    );
}

#[test]
fn mirrored_parameters_come_from_the_schema() {
    let schema = json!({ "type": "object", "properties": {
        "region": { "type": "string", "x-mcp-header": "Region" },
        "limit": { "type": "integer", "x-mcp-header": "Limit" },
        "dry": { "type": "boolean", "x-mcp-header": "Dry" },
    } });
    let parameters = MirroredParameters::from_schema(schema.as_object().unwrap()).unwrap();
    let arguments = json!({ "region": "us-west1", "limit": 42, "dry": false });

    assert_eq!(
        parameters.headers(arguments.as_object().unwrap()).unwrap(),
        [
            ("Mcp-Param-Region".to_owned(), "us-west1".to_owned()),
            ("Mcp-Param-Limit".to_owned(), "42".to_owned()),
            ("Mcp-Param-Dry".to_owned(), "false".to_owned()),
        ]
    );

    let duplicate = json!({ "type": "object", "properties": {
        "a": { "type": "string", "x-mcp-header": "Region" },
        "b": { "type": "string", "x-mcp-header": "region" },
    } });
    assert!(
        MirroredParameters::from_schema(duplicate.as_object().unwrap())
            .unwrap_err()
            .to_string()
            .contains("is used more than once")
    );
}

#[test]
fn completions_filter_by_prefix_and_cap_at_one_hundred() {
    let completion = CompletionResponse::match_items(["Apple", "apricot", "banana"]).resolve("ap");
    assert_eq!(completion.values(), ["Apple", "apricot"]);

    let many: Vec<String> = (0..150).map(|index| index.to_string()).collect();
    let result = CompletionResponse::result(many);
    assert_eq!(result.values().len(), 100);
    assert!(result.has_more());
}

#[test]
fn responses_serialize_their_content() {
    let text = Response::text("Hello").with_meta("k", "v");
    assert_eq!(
        text.content().to_value(),
        json!({ "type": "text", "text": "Hello", "_meta": { "k": "v" } })
    );

    let image = Response::image(b"png".to_vec(), "image/png");
    assert_eq!(
        image.content().to_value(),
        json!({ "type": "image", "data": "cG5n", "mimeType": "image/png" })
    );

    assert!(Response::blob(b"x".to_vec()).content().to_tool().is_err());
    assert!(Response::error("Oops").is_error());

    let structured = Response::structured(json!({ "a": 1 }));
    assert_eq!(
        structured.structured_content(),
        Some(&json!({ "a": 1 }).as_object().unwrap().clone())
    );

    let link = laravel_mcp::ResourceLink::new("file:///report.json", "Report").mime_type("application/json");
    assert_eq!(
        Response::resource_link(link).content().to_value(),
        json!({ "type": "resource_link", "uri": "file:///report.json", "name": "Report", "mimeType": "application/json" })
    );

    let _ = Map::<String, serde_json::Value>::new();
}
