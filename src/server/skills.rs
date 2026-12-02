//! Skills: directories of instructions and reference files, with a `SKILL.md` whose YAML
//! frontmatter names and describes the skill, which the server offers through the skills
//! extension and as resources.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::json_rpc::Object;
use crate::request::Request;
use crate::response::{Reply, Response};

/// The most files a skill may hold.
pub const MAX_FILES: usize = 512;

/// The most bytes a skill's files may hold together, and any one file.
pub const MAX_SIZE: u64 = 16_777_216;

/// A skill: a directory with a `SKILL.md`.
///
/// ```
/// use laravel_mcp::Skill;
///
/// pub struct ReleaseChecklistSkill;
///
/// impl Skill for ReleaseChecklistSkill {
///     fn path(&self) -> String {
///         "skills/release-checklist".into()
///     }
/// }
/// ```
pub trait Skill: Send + Sync + 'static {
    /// The skill's directory. A relative path is relative to the application's `resources`
    /// directory.
    fn path(&self) -> String;

    /// The URI of the skill's `SKILL.md`, which must end with `/<name>/SKILL.md`. Defaults to
    /// `skill://<name>/SKILL.md`.
    fn uri(&self) -> Option<String> {
        None
    }

    /// Whether the server offers the skill for this request.
    fn should_register(&self, request: &Request) -> impl Future<Output = bool> + Send {
        let _ = request;
        async { true }
    }
}

/// A skill without its type.
pub trait DynSkill: Send + Sync {
    /// See [`Skill::path`].
    fn path(&self) -> String;
    /// See [`Skill::uri`].
    fn uri(&self) -> Option<String>;
    /// See [`Skill::should_register`].
    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool>;
}

impl<S: Skill> DynSkill for S {
    fn path(&self) -> String {
        Skill::path(self)
    }

    fn uri(&self) -> Option<String> {
        Skill::uri(self)
    }

    fn should_register<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, bool> {
        Box::pin(Skill::should_register(self, request))
    }
}

/// A skill given only by its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectorySkill(pub String);

impl Skill for DirectorySkill {
    fn path(&self) -> String {
        self.0.clone()
    }
}

/// A skill or problem with one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSkill(pub String);

impl std::fmt::Display for InvalidSkill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidSkill {}

/// A registered skill, with its files and frontmatter read from disk.
#[derive(Clone)]
pub struct ResolvedSkill {
    skill: Arc<dyn DynSkill>,
    frontmatter: Arc<OnceLock<Result<Object, InvalidSkill>>>,
}

impl std::fmt::Debug for ResolvedSkill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedSkill")
            .field("path", &self.skill.path())
            .finish_non_exhaustive()
    }
}

impl ResolvedSkill {
    /// Wrap a skill.
    #[must_use]
    pub fn new(skill: Arc<dyn DynSkill>) -> Self {
        Self {
            skill,
            frontmatter: Arc::new(OnceLock::new()),
        }
    }

    /// The skill's directory, as an absolute path or one relative to `resources`.
    #[must_use]
    pub fn directory(&self) -> PathBuf {
        let path = self.skill.path();
        let trimmed = path.trim_end_matches(['/', '\\']);
        let path = Path::new(trimmed);

        if path.is_absolute() || is_windows_absolute(trimmed) {
            return path.to_path_buf();
        }

        match laravel::context::Context::current() {
            Some(_) => laravel::config().app.resource_path(path),
            None => Path::new("resources").join(path),
        }
    }

    /// The frontmatter of the skill's `SKILL.md`.
    ///
    /// # Errors
    ///
    /// Fails when `SKILL.md` can't be read, has no frontmatter, or its frontmatter is invalid.
    pub fn frontmatter(&self) -> Result<Object, InvalidSkill> {
        self.frontmatter
            .get_or_init(|| {
                self.read("SKILL.md")
                    .and_then(|contents| self.parse(&String::from_utf8_lossy(&contents)))
            })
            .clone()
    }

    /// The URI of the skill's `SKILL.md`.
    ///
    /// # Errors
    ///
    /// Fails when the frontmatter is invalid or the URI doesn't end with the skill's name.
    pub fn uri(&self) -> Result<String, InvalidSkill> {
        self.uri_for(&self.frontmatter()?)
    }

    /// The skill's files, relative to its directory and sorted, without hidden files and links.
    ///
    /// # Errors
    ///
    /// Fails when the directory doesn't exist, or holds too many files or bytes.
    pub fn files(&self) -> Result<Vec<String>, InvalidSkill> {
        let directory = self.directory();

        if !directory.is_dir() {
            return Err(InvalidSkill(format!(
                "The skill directory [{}] does not exist.",
                directory.display()
            )));
        }

        let mut files = Vec::new();
        let mut size = 0;
        let mut pending = vec![directory.clone()];
        while let Some(current) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_dir() {
                    pending.push(entry.path());
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }

                let relative = entry
                    .path()
                    .strip_prefix(&directory)
                    .map(|path| path.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                files.push(relative);
                size += entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);

                if files.len() > MAX_FILES || size > MAX_SIZE {
                    return Err(InvalidSkill(format!(
                        "The skill [{}] must not contain more than {MAX_FILES} files or {} MiB.",
                        directory.display(),
                        MAX_SIZE / 1_048_576
                    )));
                }
            }
        }

        files.sort();

        Ok(files)
    }

    /// A file of the skill.
    ///
    /// # Errors
    ///
    /// Fails when the file is outside the skill's directory, isn't a file, or is too large.
    pub fn read(&self, file: &str) -> Result<Vec<u8>, InvalidSkill> {
        let unreadable = || InvalidSkill(format!("The skill file [{file}] is not readable."));
        let directory = std::fs::canonicalize(self.directory()).map_err(|_| unreadable())?;
        let path = std::fs::canonicalize(self.directory().join(file)).map_err(|_| unreadable())?;

        if path == directory || !path.starts_with(&directory) || !path.is_file() {
            return Err(unreadable());
        }
        if std::fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or(u64::MAX)
            > MAX_SIZE
        {
            return Err(unreadable());
        }

        std::fs::read(&path).map_err(|_| unreadable())
    }

    /// The resource of one of the skill's files.
    ///
    /// # Errors
    ///
    /// Fails when the frontmatter is invalid.
    pub fn resource(&self, file: &str) -> Result<SkillResource, InvalidSkill> {
        self.make_resource(&self.frontmatter()?, file)
    }

    /// The resource of the skill's file at a URI, or `None` when the URI isn't one of its files.
    #[must_use]
    pub fn resource_for(&self, uri: &str) -> Option<SkillResource> {
        let frontmatter = self.frontmatter().ok()?;
        let base = raw_url_decode(&file_uri(&self.uri_for(&frontmatter).ok()?, ""));
        let uri = raw_url_decode(uri);

        let file = uri.strip_prefix(&base)?;

        if self.files().ok()?.iter().any(|candidate| candidate == file) {
            self.make_resource(&frontmatter, file).ok()
        } else {
            None
        }
    }

    /// The skill as `skills/list` and `skills/get` return it: its URI, frontmatter, and a
    /// manifest of its files with their digests and sizes.
    ///
    /// # Errors
    ///
    /// Fails when a file can't be read.
    pub fn to_object(&self) -> Result<Object, InvalidSkill> {
        let contents = self.read("SKILL.md")?;
        let frontmatter = self.frontmatter()?;
        let uri = self.uri_for(&frontmatter)?;

        let mut resources = Vec::new();
        for file in self.files()? {
            let bytes = if file == "SKILL.md" {
                contents.clone()
            } else {
                self.read(&file)?
            };
            let mut resource = Map::new();
            resource.insert("uri".into(), file_uri(&uri, &file).into());
            resource.insert(
                "digest".into(),
                format!("sha256:{}", hex::encode(Sha256::digest(&bytes))).into(),
            );
            resource.insert("size".into(), bytes.len().into());
            resources.push(Value::Object(resource));
        }

        let mut skill = Map::new();
        skill.insert("uri".into(), uri.into());
        skill.insert("frontmatter".into(), Value::Object(frontmatter));
        skill.insert("resources".into(), Value::Array(resources));

        Ok(skill)
    }

    fn parse(&self, contents: &str) -> Result<Object, InvalidSkill> {
        let block = Regex::new(r"(?s)\A(?:\x{FEFF})?---(?:\r\n|\n|\r)(.*?)(?:\r\n|\n|\r)---(?:\r\n|\n|\r|\z)")
            .expect("the pattern is valid");

        let Some(captures) = block.captures(contents) else {
            return Err(self.invalid_frontmatter("The SKILL.md file must start with a YAML frontmatter block."));
        };

        let yaml: serde_norway::Value =
            serde_norway::from_str(&captures[1]).map_err(|error| self.invalid_frontmatter(&error.to_string()))?;
        let Value::Object(frontmatter) = yaml_to_json(yaml) else {
            return Err(self.invalid_frontmatter("The frontmatter must be a YAML mapping."));
        };

        let errors = validate_frontmatter(&frontmatter);
        if !errors.is_empty() {
            return Err(self.invalid_frontmatter(&errors.join(" ")));
        }

        let name = frontmatter["name"].as_str().unwrap_or_default();
        let directory = self.directory();
        let basename = directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name != basename {
            return Err(InvalidSkill(format!(
                "The skill name [{name}] must match its directory [{}].",
                directory.display()
            )));
        }

        Ok(frontmatter)
    }

    fn uri_for(&self, frontmatter: &Object) -> Result<String, InvalidSkill> {
        let name = frontmatter.get("name").and_then(Value::as_str).unwrap_or_default();
        let uri = self
            .skill
            .uri()
            .unwrap_or_else(|| format!("skill://{}/SKILL.md", raw_url_encode(name)));

        let valid = uri.strip_suffix("/SKILL.md").is_some_and(|prefix| {
            let basename = prefix.rsplit('/').next().unwrap_or(prefix);
            raw_url_decode(basename) == name
        });

        if !valid {
            return Err(InvalidSkill(format!(
                "The skill URI [{uri}] must end with [/{name}/SKILL.md]."
            )));
        }

        Ok(uri)
    }

    fn make_resource(&self, frontmatter: &Object, file: &str) -> Result<SkillResource, InvalidSkill> {
        let name = frontmatter
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let uri = file_uri(&self.uri_for(frontmatter)?, file);

        Ok(if file == "SKILL.md" {
            let description = frontmatter
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            SkillResource {
                skill: self.clone(),
                file: file.to_owned(),
                uri,
                name: name.clone(),
                title: name,
                description,
            }
        } else {
            SkillResource {
                skill: self.clone(),
                file: file.to_owned(),
                uri,
                name: file.to_owned(),
                title: file.to_owned(),
                description: format!("The [{file}] file of the [{name}] skill."),
            }
        })
    }

    fn invalid_frontmatter(&self, reason: &str) -> InvalidSkill {
        InvalidSkill(format!(
            "The skill [{}] has an invalid SKILL.md frontmatter: {reason}",
            self.directory().display()
        ))
    }
}

fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn validate_frontmatter(frontmatter: &Object) -> Vec<String> {
    let mut errors = Vec::new();
    let name_pattern = Regex::new(r"\A[\p{Ll}\p{Lo}\p{N}]+(?:-[\p{Ll}\p{Lo}\p{N}]+)*\z").expect("the pattern is valid");

    match frontmatter.get("name") {
        None | Some(Value::Null) => errors.push("The name field is required.".to_owned()),
        Some(Value::String(name)) if name.is_empty() => errors.push("The name field is required.".to_owned()),
        Some(Value::String(name)) => {
            if name.chars().count() > 64 {
                errors.push("The name field must not be greater than 64 characters.".to_owned());
            }
            if !name_pattern.is_match(name) {
                errors.push("The name field format is invalid.".to_owned());
            }
        }
        Some(_) => errors.push("The name field must be a string.".to_owned()),
    }

    match frontmatter.get("description") {
        None | Some(Value::Null) => errors.push("The description field is required.".to_owned()),
        Some(Value::String(description)) if description.is_empty() => {
            errors.push("The description field is required.".to_owned());
        }
        Some(Value::String(description)) => {
            if description.chars().count() > 1024 {
                errors.push("The description field must not be greater than 1024 characters.".to_owned());
            }
        }
        Some(_) => errors.push("The description field must be a string.".to_owned()),
    }

    match frontmatter.get("compatibility") {
        None => {}
        Some(Value::String(compatibility)) => {
            if compatibility.chars().count() > 500 {
                errors.push("The compatibility field must not be greater than 500 characters.".to_owned());
            }
        }
        Some(_) => errors.push("The compatibility field must be a string.".to_owned()),
    }

    match frontmatter.get("metadata") {
        None => {}
        Some(Value::Object(metadata)) => {
            for (key, value) in metadata {
                if !value.is_string() {
                    errors.push(format!("The metadata.{key} field must be a string."));
                }
            }
        }
        Some(Value::Array(items)) => {
            for (index, value) in items.iter().enumerate() {
                if !value.is_string() {
                    errors.push(format!("The metadata.{index} field must be a string."));
                }
            }
        }
        Some(_) => errors.push("The metadata field must be an array.".to_owned()),
    }

    errors
}

fn yaml_to_json(value: serde_norway::Value) -> Value {
    match value {
        serde_norway::Value::Null => Value::Null,
        serde_norway::Value::Bool(value) => Value::Bool(value),
        serde_norway::Value::Number(number) => serde_json::to_value(&number).unwrap_or(Value::Null),
        serde_norway::Value::String(text) => Value::String(text),
        serde_norway::Value::Sequence(items) => Value::Array(items.into_iter().map(yaml_to_json).collect()),
        serde_norway::Value::Mapping(mapping) => Value::Object(
            mapping
                .into_iter()
                .map(|(key, value)| {
                    let key = match key {
                        serde_norway::Value::String(key) => key,
                        other => serde_norway::to_string(&other)
                            .map(|text| text.trim().to_owned())
                            .unwrap_or_default(),
                    };
                    (key, yaml_to_json(value))
                })
                .collect(),
        ),
        serde_norway::Value::Tagged(tagged) => yaml_to_json(tagged.value),
    }
}

/// Percent-encode everything but unreserved characters, as PHP's `rawurlencode` does.
pub(crate) fn raw_url_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Decode percent-encoding, as PHP's `rawurldecode` does.
pub(crate) fn raw_url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            decoded.push(high * 16 + low);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn file_uri(uri: &str, file: &str) -> String {
    let base = uri.strip_suffix("SKILL.md").unwrap_or(uri);
    let path: Vec<String> = file.split('/').map(raw_url_encode).collect();

    format!("{base}{}", path.join("/"))
}

/// A file of a skill, served as a resource.
#[derive(Clone, Debug)]
pub struct SkillResource {
    skill: ResolvedSkill,
    file: String,
    uri: String,
    name: String,
    title: String,
    description: String,
}

impl SkillResource {
    /// The file, relative to the skill's directory.
    #[must_use]
    pub fn file(&self) -> &str {
        &self.file
    }
}

impl crate::Resource for SkillResource {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn description(&self) -> String {
        self.description.clone()
    }

    fn uri(&self) -> String {
        self.uri.clone()
    }

    fn mime_type(&self) -> String {
        let extension = Path::new(&self.file)
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_default();

        mime_guess::from_ext(&extension)
            .first_raw()
            .map_or_else(|| "application/octet-stream".to_owned(), str::to_owned)
    }

    async fn handle(&self, _request: Request) -> laravel::Result<Reply> {
        let contents = self.skill.read(&self.file)?;

        Ok(match String::from_utf8(contents) {
            Ok(text) => Response::text(text),
            Err(error) => Response::blob(error.into_bytes()),
        }
        .into())
    }
}
