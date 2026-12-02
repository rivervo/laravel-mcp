//! What a method handler knows about the server and the request it answers.

use std::sync::{Arc, OnceLock};

use laravel::http::HeaderMap;
use serde_json::Value;

use super::primitives::{PromptRef, ResourceRef, ToolRef};
use super::skills::{DirectorySkill, DynSkill, ResolvedSkill, SkillResource};
use super::tool_search::ToolSearch;
use crate::json_rpc::Object;
use crate::request::Request;
use crate::schema::Implementation;

/// An entry of a server's tools: a tool, or a catalog of tools behind `search_tools` and
/// `execute_tools`.
#[derive(Clone)]
pub(crate) enum ToolEntry {
    Tool(ToolRef),
    Search(Vec<ToolRef>),
}

/// An entry of a server's skills: a skill, or a skill directory.
#[derive(Clone)]
pub(crate) enum SkillEntry {
    Skill(Arc<dyn DynSkill>),
    Directory(String),
}

/// A problem with how the server is set up, such as two tools with one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidServer(pub String);

impl std::fmt::Display for InvalidServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidServer {}

/// The server's details and primitives, for the request being handled.
#[derive(Clone)]
pub struct ServerContext {
    /// The protocol versions the server accepts in a request's `_meta`.
    pub supported_protocol_versions: Vec<String>,
    /// The server's capabilities.
    pub server_capabilities: Object,
    /// The server's name, version, and icons.
    pub implementation: Implementation,
    /// The server's instructions.
    pub instructions: String,
    /// The most items a list may return at once.
    pub max_pagination_length: usize,
    /// How many items a list returns when the request doesn't say.
    pub default_pagination_length: usize,
    /// The HTTP request's headers, for a server on a web route.
    pub headers: Option<HeaderMap>,
    pub(crate) tools: Vec<ToolEntry>,
    pub(crate) resources: Vec<ResourceRef>,
    pub(crate) prompts: Vec<PromptRef>,
    pub(crate) skills: Vec<SkillEntry>,
    pub(crate) request: Request,
    pub(crate) server_url: String,
    resolved_skills: Arc<OnceLock<Vec<ResolvedSkill>>>,
}

impl std::fmt::Debug for ServerContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerContext")
            .field("implementation", &self.implementation)
            .field("supported_protocol_versions", &self.supported_protocol_versions)
            .finish_non_exhaustive()
    }
}

impl ServerContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        supported_protocol_versions: Vec<String>,
        server_capabilities: Object,
        implementation: Implementation,
        instructions: String,
        max_pagination_length: usize,
        default_pagination_length: usize,
        tools: Vec<ToolEntry>,
        resources: Vec<ResourceRef>,
        prompts: Vec<PromptRef>,
        skills: Vec<SkillEntry>,
        headers: Option<HeaderMap>,
        server_url: String,
    ) -> Self {
        Self {
            supported_protocol_versions,
            server_capabilities,
            implementation,
            instructions,
            max_pagination_length,
            default_pagination_length,
            headers,
            tools,
            resources,
            prompts,
            skills,
            request: Request::default(),
            server_url,
            resolved_skills: Arc::new(OnceLock::new()),
        }
    }

    /// The request being handled, which `should_register` receives.
    #[must_use]
    pub const fn request(&self) -> &Request {
        &self.request
    }

    pub(crate) fn with_request(mut self, request: Request) -> Self {
        self.request = request;
        self
    }

    /// The URL the server answers at.
    #[must_use]
    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    /// The tools the server offers for this request, with a catalog's `search_tools` and
    /// `execute_tools` in its place.
    ///
    /// # Errors
    ///
    /// Fails when the server has a tool catalog and two tools share a name.
    pub async fn tools(&self) -> Result<Vec<ToolRef>, InvalidServer> {
        let mut has_search = false;
        let mut candidates: Vec<ToolRef> = Vec::new();
        for entry in &self.tools {
            match entry {
                ToolEntry::Tool(tool) => candidates.push(Arc::clone(tool)),
                ToolEntry::Search(catalog) => {
                    has_search = true;
                    candidates.extend(ToolSearch::new(catalog.clone()).tools());
                }
            }
        }

        let mut tools = Vec::new();
        for tool in candidates {
            if tool.should_register(&self.request).await {
                tools.push(tool);
            }
        }

        if has_search {
            let mut names: Vec<String> = Vec::new();
            for tool in &tools {
                let name = tool.name();
                if names.contains(&name) {
                    return Err(InvalidServer(format!("Duplicate server tool name [{name}].")));
                }
                names.push(name);
            }
        }

        Ok(tools)
    }

    /// The resources, without resource templates, that the server offers for this request.
    pub async fn resources(&self) -> Vec<ResourceRef> {
        let mut resources = Vec::new();
        for resource in self
            .resources
            .iter()
            .filter(|resource| resource.uri_template().is_none())
        {
            if resource.should_register(&self.request).await {
                resources.push(Arc::clone(resource));
            }
        }
        resources
    }

    /// The resource templates the server offers for this request.
    pub async fn resource_templates(&self) -> Vec<ResourceRef> {
        let mut templates = Vec::new();
        for resource in self
            .resources
            .iter()
            .filter(|resource| resource.uri_template().is_some())
        {
            if resource.should_register(&self.request).await {
                templates.push(Arc::clone(resource));
            }
        }
        templates
    }

    /// The prompts the server offers for this request.
    pub async fn prompts(&self) -> Vec<PromptRef> {
        let mut prompts = Vec::new();
        for prompt in &self.prompts {
            if prompt.should_register(&self.request).await {
                prompts.push(Arc::clone(prompt));
            }
        }
        prompts
    }

    /// The skills the server offers for this request. A skill whose files or frontmatter are
    /// invalid, or whose URI another skill has, is reported and left out.
    pub async fn skills(&self) -> Vec<ResolvedSkill> {
        if let Some(skills) = self.resolved_skills.get() {
            return skills.clone();
        }

        let mut resolved: Vec<ResolvedSkill> = Vec::new();
        let mut uris: Vec<String> = Vec::new();
        for entry in &self.skills {
            let skill: Arc<dyn DynSkill> = match entry {
                SkillEntry::Skill(skill) => Arc::clone(skill),
                SkillEntry::Directory(path) => Arc::new(DirectorySkill(path.clone())),
            };
            if !skill.should_register(&self.request).await {
                continue;
            }

            let skill = ResolvedSkill::new(skill);
            let checked = skill.files().and_then(|_| skill.uri()).and_then(|uri| {
                if uris.contains(&uri) {
                    Err(super::skills::InvalidSkill(format!(
                        "The skill URI [{uri}] is already registered."
                    )))
                } else {
                    Ok(uri)
                }
            });

            match checked {
                Ok(uri) => {
                    uris.push(uri);
                    resolved.push(skill);
                }
                Err(error) => report(error),
            }
        }

        let _ = self.resolved_skills.set(resolved.clone());

        resolved
    }

    /// The resource of a skill's file at a URI.
    pub async fn skill_resource(&self, uri: &str) -> Option<SkillResource> {
        self.skills().await.iter().find_map(|skill| skill.resource_for(uri))
    }

    /// How many items a list returns: the requested number, up to the maximum.
    #[must_use]
    pub fn per_page(&self, requested: Option<usize>) -> usize {
        requested
            .unwrap_or(self.default_pagination_length)
            .min(self.max_pagination_length)
    }

    /// Whether the server has a capability.
    #[must_use]
    pub fn has_capability(&self, capability: &str) -> bool {
        self.server_capabilities.contains_key(capability)
    }

    /// The server's capabilities, as JSON.
    #[must_use]
    pub fn capabilities_value(&self) -> Value {
        Value::Object(self.server_capabilities.clone())
    }
}

/// Report an error through the application's error handler, or log it outside the application.
pub(crate) fn report(error: impl std::error::Error + Send + Sync + 'static) {
    laravel::report(laravel::Error::from(error));
}
