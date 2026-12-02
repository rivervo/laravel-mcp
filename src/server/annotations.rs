//! Annotations: hints about a tool's behavior, and the audience, priority, and age of a
//! resource.

use serde_json::Value;

use crate::enums::Role;
use crate::json_rpc::Object;

/// Hints about how a tool behaves, which clients show and use to decide whether to ask before
/// calling it.
///
/// ```
/// use laravel_mcp::ToolAnnotations;
///
/// let annotations = ToolAnnotations::new().read_only().idempotent();
///
/// assert_eq!(annotations.to_object()["readOnlyHint"], true);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolAnnotations(Object);

impl ToolAnnotations {
    /// No annotations.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The tool doesn't change its environment (`readOnlyHint`).
    #[must_use]
    pub fn read_only(self) -> Self {
        self.with("readOnlyHint", true)
    }

    /// Whether the tool doesn't change its environment (`readOnlyHint`).
    #[must_use]
    pub fn is_read_only(self, value: bool) -> Self {
        self.with("readOnlyHint", value)
    }

    /// The tool may destroy data (`destructiveHint`).
    #[must_use]
    pub fn destructive(self) -> Self {
        self.with("destructiveHint", true)
    }

    /// Whether the tool may destroy data (`destructiveHint`).
    #[must_use]
    pub fn is_destructive(self, value: bool) -> Self {
        self.with("destructiveHint", value)
    }

    /// Calling the tool again with the same arguments has no further effect (`idempotentHint`).
    #[must_use]
    pub fn idempotent(self) -> Self {
        self.with("idempotentHint", true)
    }

    /// Whether calling the tool again has no further effect (`idempotentHint`).
    #[must_use]
    pub fn is_idempotent(self, value: bool) -> Self {
        self.with("idempotentHint", value)
    }

    /// The tool reaches beyond the application, such as the web (`openWorldHint`).
    #[must_use]
    pub fn open_world(self) -> Self {
        self.with("openWorldHint", true)
    }

    /// Whether the tool reaches beyond the application (`openWorldHint`).
    #[must_use]
    pub fn is_open_world(self, value: bool) -> Self {
        self.with("openWorldHint", value)
    }

    /// Any other annotation, such as `title` to replace the tool's title in its annotations.
    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }

    /// Whether there are no annotations.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The annotations as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        self.0.clone()
    }
}

/// Annotations of a resource: who it's for, how important it is, and when it last changed.
///
/// ```
/// use laravel_mcp::{ResourceAnnotations, Role};
///
/// let annotations = ResourceAnnotations::new()
///     .audience([Role::User])
///     .priority(0.7)
///     .last_modified("2026-05-01T00:00:00Z");
///
/// assert_eq!(annotations.to_object()["priority"], 0.7);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResourceAnnotations(Object);

impl ResourceAnnotations {
    /// No annotations.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Who the resource is for (`audience`).
    #[must_use]
    pub fn audience(mut self, roles: impl IntoIterator<Item = Role>) -> Self {
        let roles: Vec<Value> = roles.into_iter().map(|role| role.value().into()).collect();
        self.0.insert("audience".into(), Value::Array(roles));
        self
    }

    /// How important the resource is, from `0.0` to `1.0` (`priority`).
    ///
    /// # Panics
    ///
    /// Panics when the priority is outside `0.0..=1.0`.
    #[must_use]
    pub fn priority(mut self, priority: f64) -> Self {
        assert!(
            (0.0..=1.0).contains(&priority),
            "Priority must be between 0.0 and 1.0, got {priority}"
        );
        self.0.insert("priority".into(), priority.into());
        self
    }

    /// When the resource last changed, as an ISO 8601 timestamp (`lastModified`).
    ///
    /// # Panics
    ///
    /// Panics when the value isn't an ISO 8601 timestamp.
    #[must_use]
    pub fn last_modified(mut self, timestamp: &str) -> Self {
        assert!(
            is_iso8601(timestamp),
            "LastModified must be a valid ISO 8601 timestamp, got '{timestamp}'"
        );
        self.0.insert("lastModified".into(), timestamp.into());
        self
    }

    /// Whether there are no annotations.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The annotations as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        self.0.clone()
    }
}

/// Whether a value looks like an ISO 8601 date or date-time, such as `2026-05-01` or
/// `2026-05-01T12:00:00+02:00`.
fn is_iso8601(value: &str) -> bool {
    let pattern = regex::Regex::new(r"^\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?)?$")
        .expect("the pattern is valid");

    if !pattern.is_match(value) {
        return false;
    }

    let month: u32 = value[5..7].parse().unwrap_or(0);
    let day: u32 = value[8..10].parse().unwrap_or(0);

    (1..=12).contains(&month) && (1..=31).contains(&day)
}
