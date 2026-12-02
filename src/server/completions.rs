//! Completions: suggested values for a prompt's or resource template's arguments.

use serde_json::{Map, Value};

use crate::json_rpc::Object;

/// The most values a completion may hold.
pub const MAX_VALUES: usize = 100;

/// Suggested values for an argument.
///
/// ```
/// use laravel_mcp::CompletionResponse;
///
/// let completion = CompletionResponse::match_items(["php", "python", "rust"]).resolve("p");
///
/// assert_eq!(completion.values(), ["php", "python"]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionResponse {
    /// These values, as given.
    Direct {
        /// The values.
        values: Vec<String>,
        /// Whether there are more values than these.
        has_more: bool,
    },
    /// The items that start with what the user typed.
    Matching(Vec<String>),
}

impl CompletionResponse {
    /// No values.
    #[must_use]
    pub const fn empty() -> Self {
        Self::Direct {
            values: Vec::new(),
            has_more: false,
        }
    }

    /// These values, as given.
    ///
    /// # Panics
    ///
    /// Panics when there are more than 100 values.
    #[must_use]
    pub fn new<S: Into<String>>(values: impl IntoIterator<Item = S>, has_more: bool) -> Self {
        let values: Vec<String> = values.into_iter().map(Into::into).collect();
        assert!(
            values.len() <= MAX_VALUES,
            "Completion values cannot exceed {MAX_VALUES} items (received {})",
            values.len()
        );

        Self::Direct { values, has_more }
    }

    /// The items that start with what the user typed, ignoring case. For an enum, pass the
    /// values of its variants.
    #[must_use]
    pub fn match_items<S: Into<String>>(items: impl IntoIterator<Item = S>) -> Self {
        Self::Matching(items.into_iter().map(Into::into).collect())
    }

    /// These values, cut to the first 100 with `hasMore` set when there are more.
    #[must_use]
    pub fn result<S: Into<String>>(items: impl IntoIterator<Item = S>) -> Self {
        let mut values: Vec<String> = items.into_iter().map(Into::into).collect();
        let has_more = values.len() > MAX_VALUES;
        values.truncate(MAX_VALUES);

        Self::Direct { values, has_more }
    }

    /// The values for what the user typed.
    #[must_use]
    pub fn resolve(self, value: &str) -> Self {
        match self {
            Self::Direct { .. } => self,
            Self::Matching(items) => {
                let mut filtered = filter_by_prefix(&items, value);
                let has_more = filtered.len() > MAX_VALUES;
                filtered.truncate(MAX_VALUES);

                Self::Direct {
                    values: filtered,
                    has_more,
                }
            }
        }
    }

    /// The values.
    #[must_use]
    pub fn values(&self) -> &[String] {
        match self {
            Self::Direct { values, .. } => values,
            Self::Matching(_) => &[],
        }
    }

    /// Whether there are more values.
    #[must_use]
    pub const fn has_more(&self) -> bool {
        match self {
            Self::Direct { has_more, .. } => *has_more,
            Self::Matching(_) => false,
        }
    }

    /// The completion as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut completion = Map::new();
        completion.insert(
            "values".into(),
            Value::Array(self.values().iter().cloned().map(Value::String).collect()),
        );
        completion.insert("total".into(), self.values().len().into());
        completion.insert("hasMore".into(), self.has_more().into());
        completion
    }
}

/// The items that start with the prefix, ignoring case. An empty prefix keeps every item.
#[must_use]
pub fn filter_by_prefix(items: &[String], prefix: &str) -> Vec<String> {
    if prefix.is_empty() {
        return items.to_vec();
    }

    let prefix = prefix.to_lowercase();
    items
        .iter()
        .filter(|item| item.to_lowercase().starts_with(&prefix))
        .cloned()
        .collect()
}
