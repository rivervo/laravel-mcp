//! The middleware of web servers' routes: origin checks, `Accept` reordering, header
//! validation, and the `WWW-Authenticate` challenge.

use std::sync::{Arc, RwLock};

use laravel::axum::body::Body;
use laravel::http::{IntoResponse, Middleware, Next, Request, Response, StatusCode};
use serde_json::{Value, json};

use crate::enums::{ErrorCode, MetaKey, ProtocolVersion, RequestHeader};
use crate::json_rpc::{HeaderValue, JsonRpcRequest};

fn json(status: StatusCode, body: &Value) -> Response {
    body.to_string()
        .into_response()
        .with_status(status)
        .with_header("content-type", "application/json")
}

/// Rejects requests from browser origins other than the application's URL, loopback hosts, and
/// the `mcp.allowed_origins` setting, against DNS rebinding.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidateOrigin;

impl Middleware for ValidateOrigin {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(origin) = request.header("origin").map(str::to_owned) else {
            return Ok(next.run(request).await);
        };

        if origin_allowed(&origin) {
            return Ok(next.run(request).await);
        }

        Ok(json(
            StatusCode::FORBIDDEN,
            &json!({
                "jsonrpc": "2.0",
                "error": {
                    "code": ErrorCode::InvalidRequest.value(),
                    "message": "Forbidden: The request origin is not allowed.",
                },
            }),
        ))
    }
}

/// Whether an origin may call web servers.
#[must_use]
pub fn origin_allowed(origin: &str) -> bool {
    let Some(origin) = normalize_origin(origin) else {
        return false;
    };

    let host = origin.split_once("://").map(|(_, rest)| rest).unwrap_or_default();
    let host = if host.starts_with('[') {
        host.split_once(']').map_or(host, |(address, _)| address).to_owned() + "]"
    } else {
        host.split(':').next().unwrap_or_default().to_owned()
    };
    if ["localhost", "127.0.0.1", "[::1]"].contains(&host.as_str()) {
        return true;
    }

    let config = crate::config::current();
    if config.allowed_origins.iter().any(|allowed| allowed == "*") {
        return true;
    }

    let app_url = if laravel::context::Context::current().is_some() {
        laravel::config().app.url.clone()
    } else {
        String::new()
    };

    std::iter::once(app_url)
        .chain(config.allowed_origins)
        .filter_map(|allowed| normalize_origin(&allowed))
        .any(|allowed| allowed == origin)
}

/// An origin as `scheme://host[:port]`, lowercased and without its default port, or `None`
/// unless it's an `http` or `https` URL.
fn normalize_origin(origin: &str) -> Option<String> {
    let origin = origin.trim().to_lowercase();
    let (scheme, rest) = origin.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }

    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if authority.is_empty() {
        return None;
    }

    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (address, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':').filter(|port| !port.is_empty());
        (format!("[{address}]"), port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port).filter(|port| !port.is_empty())),
            None => (authority.to_owned(), None),
        }
    };
    if host.is_empty() || host == "[]" {
        return None;
    }

    let port = match port {
        Some(port) => Some(port.parse::<u16>().ok()?),
        None => None,
    };
    let default_port = if scheme == "https" { 443 } else { 80 };

    Some(match port.filter(|port| *port != default_port) {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Moves `application/json` to the front of the `Accept` header, so a client that accepts both
/// JSON and server-sent events gets JSON errors, such as the `401` of an authentication guard.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReorderJsonAccept;

impl Middleware for ReorderJsonAccept {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(accept) = request.header("accept").filter(|accept| accept.contains(',')) else {
            return Ok(next.run(request).await);
        };

        let mut types: Vec<String> = accept.split(',').map(|kind| kind.trim().to_owned()).collect();
        types.sort_by_key(|kind| !kind.contains("application/json"));
        let reordered = types.join(", ");

        let mut http = request.into_http();
        if let Ok(value) = laravel::http::HeaderValue::from_str(&reordered) {
            http.headers_mut().insert(laravel::http::header::ACCEPT, value);
        }

        Ok(next.run(Request::from_http(http)).await)
    }
}

/// Checks the `MCP-Protocol-Version`, `Mcp-Method`, and `Mcp-Name` headers of modern requests
/// against the body, and rejects legacy requests whose protocol version header the server
/// doesn't support.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidateMcpHeaders;

impl Middleware for ValidateMcpHeaders {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let (parts, body) = request.into_http().into_parts();
        let headers = parts.headers.clone();
        let bytes = laravel::axum::body::to_bytes(body, 16 * 1024 * 1024)
            .await
            .map_err(|error| laravel::abort_with(StatusCode::PAYLOAD_TOO_LARGE, error.to_string()))?;
        let request = Request::from_http(laravel::axum::http::Request::from_parts(
            parts,
            Body::from(bytes.clone()),
        ));

        let Ok(Value::Object(message)) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(next.run(request).await);
        };
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            return Ok(next.run(request).await);
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Ok(next.run(request).await);
        };

        let message_id = if crate::json_rpc::is_id(&id) {
            id.clone()
        } else {
            Value::from(0)
        };
        let params = message
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let message = JsonRpcRequest::new(message_id, method, params);

        if message.is_legacy() {
            return Ok(match unsupported_legacy_version(&headers, &id) {
                Some(response) => response,
                None => next.run(request).await,
            });
        }

        let version = message
            .meta()
            .and_then(|meta| meta.get(MetaKey::ProtocolVersion.value()))
            .cloned();

        let mismatch = mismatch(&headers, RequestHeader::ProtocolVersion, version.as_ref(), true)
            .or_else(|| {
                mismatch(
                    &headers,
                    RequestHeader::Method,
                    Some(&Value::from(message.method.clone())),
                    true,
                )
            })
            .or_else(|| {
                mismatch(
                    &headers,
                    RequestHeader::Name,
                    message.name().map(Value::from).as_ref(),
                    message.requires_name(),
                )
            });

        match mismatch {
            None => Ok(next.run(request).await),
            Some(mismatch) => Ok(json(
                StatusCode::BAD_REQUEST,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": ErrorCode::HeaderMismatch.value(), "message": mismatch },
                }),
            )),
        }
    }
}

/// A header's value as text, even when it holds bytes that aren't ASCII.
fn header_text(headers: &laravel::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

fn unsupported_legacy_version(headers: &laravel::http::HeaderMap, id: &Value) -> Option<Response> {
    let version = header_text(headers, RequestHeader::ProtocolVersion.value())?;
    if version.is_empty() || ProtocolVersion::initialize_supported().contains(&version) {
        return None;
    }

    if ProtocolVersion::server_supported().contains(&version) {
        return Some(json(
            StatusCode::BAD_REQUEST,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": ErrorCode::InvalidParams.value(),
                    "message": "Invalid params: The request [_meta] is missing the required [io.modelcontextprotocol/protocolVersion] member.",
                },
            }),
        ));
    }

    Some(json(
        StatusCode::BAD_REQUEST,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": ErrorCode::UnsupportedProtocolVersion.value(),
                "message": "Unsupported protocol version",
                "data": {
                    "supported": ProtocolVersion::initialize_supported(),
                    "requested": printable(&HeaderValue::new(version)),
                },
            },
        }),
    ))
}

fn mismatch(
    headers: &laravel::http::HeaderMap,
    header: RequestHeader,
    expected: Option<&Value>,
    required: bool,
) -> Option<String> {
    let name = header.value();
    let value = header_text(headers, name)
        .map(|value| value.trim_matches([' ', '\t']).to_owned())
        .unwrap_or_default();

    if value.is_empty() {
        return required.then(|| format!("Header mismatch: The [{name}] header is required."));
    }

    if !HeaderValue::is_safe(&value) {
        return Some(format!(
            "Header mismatch: The [{name}] header value contains invalid characters."
        ));
    }

    let header_value = if header == RequestHeader::Name {
        HeaderValue::from_header(&value)
    } else {
        HeaderValue::new(value)
    };

    let expected = expected?.as_str()?;
    if header_value.matches(expected) {
        return None;
    }

    Some(format!(
        "Header mismatch: The [{name}] header value [{}] does not match the request body value [{expected}].",
        printable(&header_value)
    ))
}

/// The value as is when it has no control characters, and encoded otherwise.
fn printable(value: &HeaderValue) -> String {
    if value.value.chars().any(char::is_control) {
        value.to_string()
    } else {
        value.value.clone()
    }
}

type MetadataUrlResolver = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

static RESOURCE_METADATA_URL_RESOLVER: RwLock<Option<MetadataUrlResolver>> = RwLock::new(None);

/// Adds a `WWW-Authenticate: Bearer` challenge to the `401` responses of web servers, so
/// clients know to authenticate.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddWwwAuthenticateHeader;

impl AddWwwAuthenticateHeader {
    /// Point the challenge's `resource_metadata` at the URL the callback returns for a request,
    /// such as your OAuth protected resource metadata. Without one, the challenge says
    /// `error="invalid_token"`. Pass `None` to forget the callback.
    pub fn resolve_resource_metadata_url_using(
        callback: Option<impl Fn(&Request) -> Option<String> + Send + Sync + 'static>,
    ) {
        let callback = callback.map(|callback| Arc::new(callback) as MetadataUrlResolver);
        *RESOURCE_METADATA_URL_RESOLVER
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = callback;
    }
}

impl Middleware for AddWwwAuthenticateHeader {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let resolver = RESOURCE_METADATA_URL_RESOLVER
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let url = resolver
            .and_then(|resolver| resolver(&request))
            .filter(|url| !url.is_empty());

        let response = next.run(request).await;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }

        let challenge = match url {
            Some(url) => format!("Bearer realm=\"mcp\", resource_metadata=\"{url}\""),
            None => "Bearer realm=\"mcp\", error=\"invalid_token\"".to_owned(),
        };

        Ok(response.with_header("WWW-Authenticate", challenge))
    }
}

/// Answers the `GET` and `DELETE` requests of a web server's route with `405 Method Not
/// Allowed`, since the server doesn't open streams or sessions.
pub async fn method_not_allowed() -> Response {
    String::new()
        .into_response()
        .with_status(StatusCode::METHOD_NOT_ALLOWED)
        .with_header("Allow", "POST")
}
