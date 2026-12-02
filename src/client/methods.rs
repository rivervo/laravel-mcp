//! The requests the client sends: `Laravel\Mcp\Client\Methods`.

use serde_json::{Map, Value};

use super::error;
use super::protocol::Protocol;
use crate::server::mirrored::MirroredParameters;

type Object = Map<String, Value>;

/// A request method: `Laravel\Mcp\Client\Contracts\Method`.
pub(crate) trait Method: Send + Sync {
    /// The method's name, such as `tools/list`.
    fn method(&self) -> String;

    /// The request's params.
    fn params(&self) -> Object;

    /// The headers it mirrors from its params: `MirrorsParameters::requestHeaders()`.
    fn request_headers(&self) -> laravel::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
}

/// A method with fixed params: `Ping`, `Discover`, `Initialize`, `GetPrompt`, `ReadResource`.
pub(crate) struct Simple {
    pub method: &'static str,
    pub params: Object,
}

impl Method for Simple {
    fn method(&self) -> String {
        self.method.to_owned()
    }

    fn params(&self) -> Object {
        self.params.clone()
    }
}

/// `CallTool`.
pub(crate) struct CallTool {
    pub name: String,
    pub arguments: Object,
    pub mirrored_parameters: Option<MirroredParameters>,
}

impl Method for CallTool {
    fn method(&self) -> String {
        "tools/call".to_owned()
    }

    fn params(&self) -> Object {
        let mut params = Map::new();
        params.insert("name".into(), Value::String(self.name.clone()));
        params.insert("arguments".into(), Value::Object(self.arguments.clone()));
        params
    }

    fn request_headers(&self) -> laravel::Result<Vec<(String, String)>> {
        match &self.mirrored_parameters {
            Some(parameters) => Ok(parameters.headers(&self.arguments)?),
            None => Ok(Vec::new()),
        }
    }
}

/// A page of a list: `ListTools`, `ListPrompts` and `ListResources`.
struct ListPage {
    kind: &'static str,
    cursor: Option<String>,
}

impl Method for ListPage {
    fn method(&self) -> String {
        format!("{}/list", self.kind)
    }

    fn params(&self) -> Object {
        let mut params = Map::new();
        if let Some(cursor) = &self.cursor {
            params.insert("cursor".into(), Value::String(cursor.clone()));
        }
        params
    }
}

fn singular(kind: &str) -> &str {
    kind.strip_suffix('s').unwrap_or(kind)
}

fn ucfirst(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// `PaginatesList::fetch()`: every page's payloads, up to `limit`.
pub(crate) async fn fetch_list(
    protocol: &mut Protocol,
    kind: &'static str,
    limit: Option<i64>,
) -> laravel::Result<Vec<Object>> {
    let singular = singular(kind);
    if limit == Some(0) {
        return Ok(Vec::new());
    }
    if limit.is_some_and(|limit| limit < 0) {
        return Err(error::client(format!(
            "{} list limit must be greater than or equal to zero.",
            ucfirst(singular)
        )));
    }
    let limit = limit.map(|limit| usize::try_from(limit).unwrap_or(usize::MAX));
    let mut payloads = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen: Vec<String> = Vec::new();
    loop {
        if let Some(current) = cursor.as_ref().filter(|cursor| !cursor.trim().is_empty()) {
            if seen.contains(current) {
                return Err(error::client(format!(
                    "Repeated {kind}/list cursor [{current}] received from server."
                )));
            }
            seen.push(current.clone());
        }
        let result = protocol
            .dispatch(&ListPage {
                kind,
                cursor: cursor.clone(),
            })
            .await?;
        let page = match result.get(kind) {
            Some(Value::Array(items)) => items.clone(),
            Some(Value::Object(items)) => items.values().cloned().collect(),
            _ => return Err(error::client(format!("Invalid {kind}/list response from server."))),
        };
        for payload in page {
            let Value::Object(payload) = payload else {
                return Err(error::client(format!("Invalid {singular} payload from server.")));
            };
            if limit.is_some_and(|limit| payloads.len() >= limit) {
                return Ok(payloads);
            }
            payloads.push(payload);
        }
        let next = match result.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(next)) => Some(next.clone()),
            Some(_) => return Err(error::client(format!("Invalid {kind}/list cursor from server."))),
        };
        match next {
            Some(next) if !next.trim().is_empty() => cursor = Some(next),
            _ => return Ok(payloads),
        }
    }
}
