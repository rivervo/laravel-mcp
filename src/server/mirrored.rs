//! Mirrored parameters: tool arguments that HTTP clients copy into `Mcp-Param-*` headers, so
//! proxies can route on them, and that the server checks against the body.

use std::fmt;

use serde_json::Value;

use crate::json_rpc::{HeaderValue, Object};

/// The schema keyword that mirrors a property into a header.
pub const ANNOTATION: &str = "x-mcp-header";

/// The prefix of mirrored headers.
pub const PREFIX: &str = "Mcp-Param-";

/// The largest integer a mirrored header carries exactly.
pub const SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A schema whose mirrored parameters aren't valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirroredParameterException(pub String);

impl fmt::Display for MirroredParameterException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MirroredParameterException {}

/// A path into the arguments, written as a JSON pointer such as `/target/region`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaPath(pub Vec<String>);

impl SchemaPath {
    /// The path of a child.
    #[must_use]
    pub fn child(&self, segment: &str) -> Self {
        let mut segments = self.0.clone();
        segments.push(segment.to_owned());
        Self(segments)
    }

    /// The value at the path, or `None` when it's missing.
    #[must_use]
    pub fn value_in<'a>(&self, arguments: &'a Object) -> Option<&'a Value> {
        let mut segments = self.0.iter();
        let mut value = arguments.get(segments.next()?)?;
        for segment in segments {
            value = value.as_object()?.get(segment)?;
        }
        Some(value)
    }
}

impl fmt::Display for SchemaPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for segment in &self.0 {
            write!(f, "/{}", segment.replace('~', "~0").replace('/', "~1"))?;
        }
        Ok(())
    }
}

/// The type of a mirrored parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirroredParameterType {
    /// A string.
    String,
    /// An integer.
    Integer,
    /// A boolean.
    Boolean,
}

impl MirroredParameterType {
    fn from_schema(kind: Option<&Value>) -> Option<Self> {
        match kind?.as_str()? {
            "string" => Some(Self::String),
            "integer" => Some(Self::Integer),
            "boolean" => Some(Self::Boolean),
            _ => None,
        }
    }

    /// The type's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Boolean => "boolean",
        }
    }

    /// The value as header text, or `None` when it isn't of this type.
    #[must_use]
    pub fn stringify(self, value: &Value) -> Option<String> {
        match self {
            Self::String => value.as_str().map(str::to_owned),
            Self::Boolean => value
                .as_bool()
                .map(|value| if value { "true" } else { "false" }.to_owned()),
            Self::Integer => {
                let number = value.as_number()?;
                let integer = match number.as_i64() {
                    Some(integer) => integer,
                    None => {
                        let float = number
                            .as_f64()
                            .filter(|float| float.fract() == 0.0 && float.abs() <= SAFE_INTEGER as f64)?;
                        float as i64
                    }
                };
                (integer.abs() <= SAFE_INTEGER).then(|| integer.to_string())
            }
        }
    }

    /// Whether a header carries the value.
    #[must_use]
    pub fn matches(self, header: &str, value: &Value) -> bool {
        let Some(expected) = self.stringify(value) else {
            return false;
        };
        let header = HeaderValue::from_header(header).value;

        match self {
            Self::Integer => match (parse_numeric(&header), expected.parse::<f64>().ok()) {
                (Some(header), Some(expected)) => header == expected,
                _ => false,
            },
            _ => header == expected,
        }
    }
}

/// A number as PHP's `is_numeric` reads it.
fn parse_numeric(value: &str) -> Option<f64> {
    let trimmed = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let trimmed = trimmed.trim_end_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte))
    {
        return None;
    }
    trimmed.parse::<f64>().ok().filter(|number| number.is_finite())
}

/// A property mirrored into a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirroredParameter {
    /// Where the value is in the arguments.
    pub path: SchemaPath,
    /// The header's name, after `Mcp-Param-`.
    pub name: String,
    /// The value's type.
    pub kind: MirroredParameterType,
}

impl MirroredParameter {
    /// The header, such as `Mcp-Param-Region`.
    #[must_use]
    pub fn header(&self) -> String {
        format!("{PREFIX}{}", self.name)
    }

    /// The header value for the arguments, or `None` when the value is missing or `null`.
    ///
    /// # Errors
    ///
    /// Fails when the value isn't of the parameter's type.
    pub fn value(&self, arguments: &Object) -> Result<Option<HeaderValue>, MirroredParameterException> {
        let Some(value) = self.path.value_in(arguments).filter(|value| !value.is_null()) else {
            return Ok(None);
        };

        match self.kind.stringify(value) {
            Some(text) => Ok(Some(HeaderValue::new(text))),
            None => Err(MirroredParameterException(format!(
                "The [{}] argument cannot be mirrored into the [{}] header as a [{}].",
                self.path,
                self.header(),
                self.kind.value()
            ))),
        }
    }
}

/// The mirrored parameters of a tool's input schema.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MirroredParameters(Vec<MirroredParameter>);

impl MirroredParameters {
    /// The parameters an input schema mirrors.
    ///
    /// # Errors
    ///
    /// Fails when an annotation isn't on a statically reachable string, integer, or boolean
    /// property, its name isn't a header token, or two annotations share a name.
    pub fn from_schema(schema: &Object) -> Result<Self, MirroredParameterException> {
        let parameters = parse(schema, &SchemaPath::default())?;

        let mut seen: Vec<String> = Vec::new();
        let mut duplicates: Vec<String> = Vec::new();
        for parameter in &parameters {
            let name = parameter.name.to_lowercase();
            if seen.contains(&name) {
                duplicates.push(name);
            } else {
                seen.push(name);
            }
        }
        if !duplicates.is_empty() {
            return Err(MirroredParameterException(format!(
                "the [{ANNOTATION}] value [{}] is used more than once",
                duplicates.join(", ")
            )));
        }

        Ok(Self(parameters))
    }

    /// The headers for the arguments.
    ///
    /// # Errors
    ///
    /// Fails when a value isn't of its parameter's type.
    pub fn headers(&self, arguments: &Object) -> Result<Vec<(String, String)>, MirroredParameterException> {
        let mut headers = Vec::new();
        for parameter in &self.0 {
            if let Some(value) = parameter.value(arguments)? {
                headers.push((parameter.header(), value.to_string()));
            }
        }
        Ok(headers)
    }

    /// The parameters.
    #[must_use]
    pub fn all(&self) -> &[MirroredParameter] {
        &self.0
    }

    /// How many parameters there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn unreachable_annotation() -> MirroredParameterException {
    MirroredParameterException(format!(
        "an [{ANNOTATION}] annotation sits outside the statically reachable properties"
    ))
}

fn parse(schema: &Object, path: &SchemaPath) -> Result<Vec<MirroredParameter>, MirroredParameterException> {
    let mut parameters = Vec::new();

    for (key, value) in schema {
        if key == ANNOTATION {
            return Err(unreachable_annotation());
        }

        if key != "properties" {
            if contains_annotation(value) {
                return Err(unreachable_annotation());
            }
            continue;
        }

        let Some(properties) = value.as_object() else {
            continue;
        };

        for (property, child) in properties {
            let Some(child) = child.as_object() else {
                continue;
            };
            let child_path = path.child(property);
            let mut child = child.clone();

            if child.contains_key(ANNOTATION) {
                parameters.push(parameter(&child, &child_path)?);
                child.remove(ANNOTATION);
            }

            parameters.extend(parse(&child, &child_path)?);
        }
    }

    Ok(parameters)
}

fn parameter(schema: &Object, path: &SchemaPath) -> Result<MirroredParameter, MirroredParameterException> {
    let name = schema
        .get(ANNOTATION)
        .and_then(Value::as_str)
        .filter(|name| is_token(name))
        .ok_or_else(|| {
            MirroredParameterException(format!(
                "the [{ANNOTATION}] value on [{path}] is not a valid header name token"
            ))
        })?;

    let kind = MirroredParameterType::from_schema(schema.get("type")).ok_or_else(|| {
        MirroredParameterException(format!(
            "the [{ANNOTATION}] annotation on [{path}] must sit on a string, integer, or boolean"
        ))
    })?;

    Ok(MirroredParameter {
        path: path.clone(),
        name: name.to_owned(),
        kind,
    })
}

fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn contains_annotation(value: &Value) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| key == ANNOTATION || contains_annotation(value)),
        Value::Array(items) => items.iter().any(contains_annotation),
        _ => false,
    }
}
