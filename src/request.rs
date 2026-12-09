//! The request a tool, prompt, or resource handles.

use std::any::Any;
use std::sync::Arc;

use laravel::auth::{Auth, Authenticatable};
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::validation::{InvalidInput, Rules, Validate, ValidationError};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::enums::MetaKey;
use crate::json_rpc::Object;

/// Where the request's user comes from.
#[derive(Clone, Default)]
pub(crate) enum Identity {
    /// No user, as for a server on stdio.
    #[default]
    None,
    /// The HTTP request the message arrived in, whose guards find the user.
    Http(Arc<Parts>),
    /// A user a test acts as.
    User(Arc<dyn Any + Send + Sync>),
}

/// The arguments and metadata of an MCP request, which tools, prompts, and resources receive.
///
/// ```
/// use laravel_mcp::Request;
/// use serde_json::json;
///
/// let request = Request::from_value(json!({ "city": "Paris", "days": 3, "detail": { "hourly": true } }));
///
/// assert_eq!(request.string("city").as_deref(), Some("Paris"));
/// assert_eq!(request.integer("days"), 3);
/// assert!(request.boolean("detail.hourly"));
/// ```
#[derive(Clone, Default)]
pub struct Request {
    arguments: Object,
    meta: Option<Object>,
    uri: Option<String>,
    pub(crate) identity: Identity,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("arguments", &self.arguments)
            .field("meta", &self.meta)
            .field("uri", &self.uri)
            .finish_non_exhaustive()
    }
}

impl Request {
    /// A request with arguments and metadata.
    #[must_use]
    pub fn new(arguments: Object, meta: Option<Object>) -> Self {
        Self {
            arguments,
            meta,
            uri: None,
            identity: Identity::None,
        }
    }

    /// A request whose arguments are a JSON object. Any other value gives no arguments.
    #[must_use]
    pub fn from_value(arguments: Value) -> Self {
        match arguments {
            Value::Object(arguments) => Self::new(arguments, None),
            _ => Self::default(),
        }
    }

    /// Every argument.
    #[must_use]
    pub const fn all(&self) -> &Object {
        &self.arguments
    }

    /// The arguments with the given keys.
    #[must_use]
    pub fn only(&self, keys: &[&str]) -> Object {
        self.arguments
            .iter()
            .filter(|(key, _)| keys.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// The arguments without the given keys.
    #[must_use]
    pub fn except(&self, keys: &[&str]) -> Object {
        self.arguments
            .iter()
            .filter(|(key, _)| !keys.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// An argument, by key or "dot" path such as `user.name` or `items.0`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        data_get(&self.arguments, key)
    }

    /// Whether the argument is present, even when it's `null`.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Whether any of the arguments is present.
    #[must_use]
    pub fn has_any(&self, keys: &[&str]) -> bool {
        keys.iter().any(|key| self.has(key))
    }

    /// Whether the argument is missing.
    #[must_use]
    pub fn missing(&self, key: &str) -> bool {
        !self.has(key)
    }

    /// Whether the argument is present and not blank: not `null`, an empty or whitespace string,
    /// or an empty array.
    #[must_use]
    pub fn filled(&self, key: &str) -> bool {
        self.get(key).is_some_and(|value| !is_blank(value))
    }

    /// An argument as a string. Numbers and booleans convert to their text.
    #[must_use]
    pub fn string(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::String(value) => Some(value.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(value) => Some(if *value { "1".into() } else { String::new() }),
            _ => None,
        }
    }

    /// An argument as an integer, or `0` when it's missing or not a number.
    #[must_use]
    pub fn integer(&self, key: &str) -> i64 {
        self.integer_or(key, 0)
    }

    /// An argument as an integer, or `default` when it's missing or not a number.
    #[must_use]
    pub fn integer_or(&self, key: &str, default: i64) -> i64 {
        match self.get(key) {
            Some(Value::Number(number)) => number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64))
                .unwrap_or(default),
            Some(Value::String(value)) => value.trim().parse().unwrap_or(default),
            Some(Value::Bool(value)) => i64::from(*value),
            _ => default,
        }
    }

    /// An argument as a float, or `0.0` when it's missing or not a number.
    #[must_use]
    pub fn float(&self, key: &str) -> f64 {
        match self.get(key) {
            Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
            Some(Value::String(value)) => value.trim().parse().unwrap_or(0.0),
            Some(Value::Bool(value)) => f64::from(u8::from(*value)),
            _ => 0.0,
        }
    }

    /// An argument as a boolean: `true`, `1`, `"1"`, `"true"`, `"on"`, and `"yes"` are true.
    #[must_use]
    pub fn boolean(&self, key: &str) -> bool {
        match self.get(key) {
            Some(Value::Bool(value)) => *value,
            Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value == 1.0),
            Some(Value::String(value)) => {
                matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
            }
            _ => false,
        }
    }

    /// Merge arguments over the request's arguments.
    pub fn merge(&mut self, data: Object) -> &mut Self {
        for (key, value) in data {
            self.arguments.insert(key, value);
        }
        self
    }

    /// Replace the arguments.
    pub fn set_arguments(&mut self, arguments: Object) {
        self.arguments = arguments;
    }

    /// Validate the arguments against rules.
    ///
    /// ```no_run
    /// use laravel::validation::Rule;
    /// use laravel_mcp::Request;
    ///
    /// # async fn example(request: Request) -> laravel::Result<()> {
    /// request
    ///     .validate(laravel::validation::Rules::new().field("location", [Rule::required(), Rule::max_length(100)]))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when the arguments fail the rules. A tool answers it
    /// with an error result that lists the messages.
    pub async fn validate(&self, rules: Rules) -> Result<(), ValidationError> {
        rules.validate(&self.arguments).await
    }

    /// Deserialize the arguments into `T` and validate it with its declared rules.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when the arguments don't deserialize into `T` or fail
    /// its rules.
    pub async fn validated<T: DeserializeOwned + Validate + Sync>(&self) -> Result<T, ValidationError> {
        let input = self.input::<T>()?;
        input.validate().await?;
        Ok(input)
    }

    /// Deserialize the arguments into `T`.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] naming the problem when the arguments don't fit `T`.
    pub fn input<T: DeserializeOwned>(&self) -> Result<T, ValidationError> {
        serde_json::from_value(Value::Object(self.arguments.clone()))
            .map_err(|error| ValidationError::Invalid(InvalidInput::new().with("arguments", error.to_string())))
    }

    /// The request's `_meta` object.
    #[must_use]
    pub const fn meta(&self) -> Option<&Object> {
        self.meta.as_ref()
    }

    /// Replace the request's `_meta` object.
    pub fn set_meta(&mut self, meta: Option<Object>) {
        self.meta = meta;
    }

    /// The URI a resource request reads.
    #[must_use]
    pub fn uri(&self) -> Option<&str> {
        self.uri.as_deref()
    }

    /// Set the URI a resource request reads.
    pub fn set_uri(&mut self, uri: Option<String>) {
        self.uri = uri;
    }

    /// Whether the client declared a capability in the request's `_meta`, by "dot" path such as
    /// `sampling` or `elicitation.form`. A declared object or `true` counts.
    #[must_use]
    pub fn client_supports(&self, capability: &str) -> bool {
        let declared = self
            .meta
            .as_ref()
            .and_then(|meta| meta.get(MetaKey::ClientCapabilities.value()))
            .and_then(Value::as_object)
            .and_then(|capabilities| data_get(capabilities, capability));

        match declared {
            Some(Value::Bool(value)) => *value,
            Some(Value::Object(_) | Value::Array(_)) => true,
            _ => false,
        }
    }

    /// The user who sent the request, found by the guards of the HTTP route the server is on.
    /// A server on stdio has no user.
    ///
    /// # Errors
    ///
    /// Fails as [`Auth::user`] does.
    pub async fn user<U: Authenticatable>(&self) -> laravel::Result<Option<U>> {
        match &self.identity {
            Identity::None => Ok(None),
            Identity::Http(parts) => {
                // `Auth` is the route's extractor; the cache in the request's extensions is shared
                // by the clone, so guards resolved earlier in the request are reused.
                let mut parts = Parts::clone(parts);
                Auth::<U>::from_request_parts(&mut parts, &()).await?.user().await
            }
            Identity::User(user) => Ok(user.downcast_ref::<U>().cloned()),
        }
    }

    /// Whether a user sent the request.
    ///
    /// # Errors
    ///
    /// Fails when the session guard can't load the user.
    pub async fn authenticated<U: Authenticatable>(&self) -> laravel::Result<bool> {
        Ok(self.user::<U>().await?.is_some())
    }

    /// The HTTP request the message arrived in, for a server on a web route.
    #[must_use]
    pub fn http(&self) -> Option<&Parts> {
        match &self.identity {
            Identity::Http(parts) => Some(parts),
            _ => None,
        }
    }

    /// The arguments as JSON.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::Object(self.arguments.clone())
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// The value at a "dot" path, such as `user.name` or `items.0`.
pub(crate) fn data_get<'a>(object: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    if let Some(value) = object.get(path) {
        return Some(value);
    }

    let mut segments = path.split('.');
    let mut current = object.get(segments.next()?)?;
    for segment in segments {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(current)
}
