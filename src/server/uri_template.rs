//! URI templates, such as `file://users/{userId}/files/{fileId}`, which let one resource serve
//! many URIs.

use std::fmt;

use regex::Regex;
use serde_json::Map;

const MAX_TEMPLATE_LENGTH: usize = 1_000_000;
const MAX_VARIABLE_LENGTH: usize = 1_000_000;
const MAX_TEMPLATE_EXPRESSIONS: usize = 10_000;
const MAX_REGEX_LENGTH: usize = 1_000_000;

/// A URI template with `{variable}` placeholders. Each placeholder matches one path segment.
///
/// ```
/// use laravel_mcp::UriTemplate;
///
/// let template = UriTemplate::new("file://users/{userId}/files/{fileId}");
/// let variables = template.matches("file://users/7/files/report").unwrap().unwrap();
///
/// assert_eq!(variables["userId"], "7");
/// assert_eq!(variables["fileId"], "report");
/// ```
#[derive(Debug, Clone)]
pub struct UriTemplate {
    template: String,
    variable_names: Vec<String>,
    regex: Regex,
}

/// A template or URI that isn't valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidUriTemplate(pub String);

impl fmt::Display for InvalidUriTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidUriTemplate {}

fn validate_length(value: &str, max: usize, context: &str) -> Result<(), InvalidUriTemplate> {
    let length = value.chars().count();
    if length > max {
        return Err(InvalidUriTemplate(format!(
            "{context} exceeds the maximum length of {max} characters (received {length})"
        )));
    }

    Ok(())
}

impl UriTemplate {
    /// Parse a template.
    ///
    /// # Panics
    ///
    /// Panics when the template isn't valid, as [`try_new`](Self::try_new) reports.
    #[must_use]
    #[track_caller]
    pub fn new(template: &str) -> Self {
        match Self::try_new(template) {
            Ok(template) => template,
            Err(error) => panic!("{error}"),
        }
    }

    /// Parse a template.
    ///
    /// # Errors
    ///
    /// Fails when the template is too long, has no scheme, or has no placeholder.
    pub fn try_new(template: &str) -> Result<Self, InvalidUriTemplate> {
        validate_length(template, MAX_TEMPLATE_LENGTH, "Template")?;

        let valid = Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*://[^\n]*\{[^{}]+\}[^\n]*").expect("the pattern is valid");
        if !valid.is_match(template) {
            return Err(InvalidUriTemplate(
                "Invalid URI template: must be a valid URI template with at least one placeholder.".into(),
            ));
        }

        let placeholder = Regex::new(r"\{([A-Za-z0-9_]+)\}").expect("the pattern is valid");
        let mut variable_names = Vec::new();
        for captures in placeholder.captures_iter(template) {
            if variable_names.len() + 1 > MAX_TEMPLATE_EXPRESSIONS {
                return Err(InvalidUriTemplate(format!(
                    "Template contains too many expressions (max {MAX_TEMPLATE_EXPRESSIONS})"
                )));
            }
            let name = &captures[1];
            validate_length(name, MAX_VARIABLE_LENGTH, "Variable name")?;
            variable_names.push(name.to_owned());
        }

        let mut pattern = String::from("^");
        let mut last = 0;
        for found in placeholder.find_iter(template) {
            pattern.push_str(&regex::escape(&template[last..found.start()]));
            pattern.push_str("([^/]+)");
            last = found.end();
        }
        pattern.push_str(&regex::escape(&template[last..]));
        pattern.push('$');
        validate_length(&pattern, MAX_REGEX_LENGTH, "Generated regex pattern")?;

        let regex = Regex::new(&pattern)
            .map_err(|error| InvalidUriTemplate(format!("Failed to compile URI template regex: {error}")))?;

        Ok(Self {
            template: template.to_owned(),
            variable_names,
            regex,
        })
    }

    /// The variables a URI fills, or `None` when the URI doesn't match the template.
    ///
    /// # Errors
    ///
    /// Fails when the URI is too long.
    pub fn matches(&self, uri: &str) -> Result<Option<Map<String, serde_json::Value>>, InvalidUriTemplate> {
        validate_length(uri, MAX_TEMPLATE_LENGTH, "URI")?;

        let Some(captures) = self.regex.captures(uri) else {
            return Ok(None);
        };

        let mut variables = Map::new();
        for (index, name) in self.variable_names.iter().enumerate() {
            let value = captures.get(index + 1).map_or("", |found| found.as_str());
            variables.insert(name.clone(), value.into());
        }

        Ok(Some(variables))
    }

    /// The variables' names, without duplicates.
    #[must_use]
    pub fn variable_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in &self.variable_names {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }
}

impl fmt::Display for UriTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.template)
    }
}

impl PartialEq for UriTemplate {
    fn eq(&self, other: &Self) -> bool {
        self.template == other.template
    }
}
