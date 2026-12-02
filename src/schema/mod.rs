//! Schemas: JSON Schema types for tool input and output, icons, and implementation info.

mod json_schema;

pub use json_schema::{JsonSchema, Properties, Type};

use serde_json::{Map, Value};

use crate::enums::IconTheme;

/// An icon for a server or primitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    /// The icon's URL.
    pub src: String,
    /// The icon's MIME type.
    pub mime_type: Option<String>,
    /// The sizes the icon is available in, such as `48x48`.
    pub sizes: Vec<String>,
    /// The theme the icon suits.
    pub theme: Option<IconTheme>,
}

impl Icon {
    /// An icon at a URL, or at a path of the application's public assets, which becomes a URL
    /// under the application's URL.
    #[must_use]
    pub fn from(src: &str) -> Self {
        let src = if has_scheme(src) { src.to_owned() } else { asset(src) };

        Self {
            src,
            mime_type: None,
            sizes: Vec::new(),
            theme: None,
        }
    }

    /// Set the MIME type.
    #[must_use]
    pub fn mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// Set the sizes.
    #[must_use]
    pub fn sizes<S: Into<String>>(mut self, sizes: impl IntoIterator<Item = S>) -> Self {
        self.sizes = sizes.into_iter().map(Into::into).collect();
        self
    }

    /// Set the theme.
    #[must_use]
    pub const fn theme(mut self, theme: IconTheme) -> Self {
        self.theme = Some(theme);
        self
    }

    /// The icon as JSON, without the members it doesn't set.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut icon = Map::new();
        icon.insert("src".into(), self.src.clone().into());
        if let Some(mime_type) = &self.mime_type {
            icon.insert("mimeType".into(), mime_type.clone().into());
        }
        if !self.sizes.is_empty() {
            icon.insert("sizes".into(), self.sizes.clone().into());
        }
        if let Some(theme) = self.theme {
            icon.insert("theme".into(), theme.value().into());
        }

        Value::Object(icon)
    }
}

fn has_scheme(src: &str) -> bool {
    let Some((scheme, _)) = src.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|char| char.is_ascii_alphanumeric() || matches!(char, '+' | '-' | '.'))
}

/// The URL of a public asset, as Laravel's `asset()` helper builds it.
fn asset(path: &str) -> String {
    let root = laravel::context::Context::current()
        .map(|_| laravel::config().app.url.clone())
        .unwrap_or_else(|| "http://localhost".to_owned());

    format!("{}/{}", root.trim_end_matches('/'), path.trim_start_matches('/'))
}

/// The name, version, and details of an MCP server or client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Implementation {
    /// The name.
    pub name: String,
    /// The version.
    pub version: String,
    /// A human-readable title.
    pub title: Option<String>,
    /// A description.
    pub description: Option<String>,
    /// Icons.
    pub icons: Vec<Icon>,
    /// The website.
    pub website_url: Option<String>,
}

impl Implementation {
    /// An implementation with a name and a version.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            title: None,
            description: None,
            icons: Vec::new(),
            website_url: None,
        }
    }

    /// The implementation as JSON, without the members it doesn't set.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut info = Map::new();
        info.insert("name".into(), self.name.clone().into());
        info.insert("version".into(), self.version.clone().into());
        if let Some(title) = &self.title {
            info.insert("title".into(), title.clone().into());
        }
        if let Some(description) = &self.description {
            info.insert("description".into(), description.clone().into());
        }
        if !self.icons.is_empty() {
            info.insert("icons".into(), self.icons.iter().map(Icon::to_value).collect());
        }
        if let Some(website_url) = &self.website_url {
            info.insert("websiteUrl".into(), website_url.clone().into());
        }

        Value::Object(info)
    }

    /// Parse an implementation from JSON, or `None` when a member has the wrong type.
    #[must_use]
    pub fn from_value(data: &Value) -> Option<Self> {
        let data = data.as_object()?;
        let string = |key: &str| -> Option<Option<String>> {
            match data.get(key) {
                None => Some(None),
                Some(Value::String(value)) => Some(Some(value.clone()).filter(|value| !value.is_empty())),
                Some(_) => None,
            }
        };

        let name = data.get("name")?.as_str()?.to_owned();
        let version = data.get("version")?.as_str()?.to_owned();
        let icons = match data.get("icons") {
            None => Vec::new(),
            Some(Value::Array(icons)) => icons
                .iter()
                .map(|icon| {
                    let icon = icon.as_object()?;
                    let mut parsed = Icon::from(icon.get("src")?.as_str()?);
                    match icon.get("mimeType") {
                        None => {}
                        Some(Value::String(mime_type)) if !mime_type.is_empty() => {
                            parsed.mime_type = Some(mime_type.clone());
                        }
                        Some(Value::String(_)) => {}
                        Some(_) => return None,
                    }
                    match icon.get("sizes") {
                        None => {}
                        Some(Value::Array(sizes)) => {
                            parsed.sizes = sizes.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                        }
                        Some(_) => return None,
                    }
                    match icon.get("theme") {
                        None => {}
                        Some(Value::String(theme)) => parsed.theme = IconTheme::try_from_str(theme),
                        Some(_) => return None,
                    }
                    Some(parsed)
                })
                .collect::<Option<Vec<_>>>()?,
            Some(_) => return None,
        };

        Some(Self {
            name,
            version,
            title: string("title")?,
            description: string("description")?,
            icons,
            website_url: string("websiteUrl")?,
        })
    }
}
