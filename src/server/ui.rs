//! MCP Apps: resources that render an interactive HTML interface in the client, and the tools
//! that open them.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::json_rpc::Object;

/// The JavaScript SDK that app views load to talk to the client, from Laravel MCP.
pub const MCP_SDK: &str = include_str!("../../resources/js/mcp-sdk.min.js");

/// The suffix of the sandbox domain Claude serves app resources from.
pub const CLAUDE_DOMAIN_SUFFIX: &str = ".claudemcpcontent.com";

/// The MIME type of an app resource.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// A front-end library an app view may load from a CDN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Library {
    /// Tailwind CSS.
    Tailwind,
    /// Alpine.js.
    Alpine,
}

impl Library {
    /// The library's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Tailwind => "tailwind",
            Self::Alpine => "alpine",
        }
    }

    /// The domains the library loads from, which the app's CSP must allow.
    #[must_use]
    pub fn domains(self) -> Vec<String> {
        match self {
            Self::Tailwind => vec!["https://cdn.tailwindcss.com".into()],
            Self::Alpine => vec!["https://cdn.jsdelivr.net".into()],
        }
    }

    /// The tags that load the library.
    #[must_use]
    pub fn script_tags(self) -> Vec<String> {
        match self {
            Self::Tailwind => vec![
                r#"<script src="https://cdn.tailwindcss.com"></script>"#.into(),
                r#"<script>tailwind.config = { darkMode: ['selector', '[data-theme="dark"]'] }</script>"#.into(),
            ],
            Self::Alpine => vec![
                "<style>[x-cloak] { display: none !important; }</style>".into(),
                r#"<script defer src="https://cdn.jsdelivr.net/npm/alpinejs@3/dist/cdn.min.js"></script>"#.into(),
            ],
        }
    }
}

/// A browser permission an app may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// The camera.
    Camera,
    /// The microphone.
    Microphone,
    /// The location.
    Geolocation,
    /// Writing to the clipboard.
    ClipboardWrite,
}

impl Permission {
    /// The permission's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::ClipboardWrite => "clipboardWrite",
        }
    }
}

/// Who may see a tool that renders an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visibility {
    /// The model.
    Model,
    /// The app.
    App,
}

impl Visibility {
    /// The visibility's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::App => "app",
        }
    }
}

/// The domains an app's content security policy allows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Csp {
    connect_domains: Option<Vec<String>>,
    resource_domains: Option<Vec<String>>,
    frame_domains: Option<Vec<String>>,
    base_uri_domains: Option<Vec<String>>,
}

impl Csp {
    /// A policy that allows no extra domains.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The domains the app may connect to.
    #[must_use]
    pub fn connect_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.connect_domains = Some(domains.into_iter().map(Into::into).collect());
        self
    }

    /// The domains the app may load resources from.
    #[must_use]
    pub fn resource_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.resource_domains = Some(domains.into_iter().map(Into::into).collect());
        self
    }

    /// The domains the app may frame.
    #[must_use]
    pub fn frame_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.frame_domains = Some(domains.into_iter().map(Into::into).collect());
        self
    }

    /// The domains the app's base URI may point at.
    #[must_use]
    pub fn base_uri_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.base_uri_domains = Some(domains.into_iter().map(Into::into).collect());
        self
    }

    /// The policy as JSON, without empty lists.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut csp = Map::new();
        for (key, domains) in [
            ("connectDomains", &self.connect_domains),
            ("resourceDomains", &self.resource_domains),
            ("frameDomains", &self.frame_domains),
            ("baseUriDomains", &self.base_uri_domains),
        ] {
            if let Some(domains) = domains.as_ref().filter(|domains| !domains.is_empty()) {
                csp.insert(key.into(), domains.clone().into());
            }
        }
        csp
    }
}

/// The browser permissions an app asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Permissions(Vec<Permission>);

impl Permissions {
    /// No permissions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The camera.
    #[must_use]
    pub fn camera(self) -> Self {
        self.allow([Permission::Camera])
    }

    /// The microphone.
    #[must_use]
    pub fn microphone(self) -> Self {
        self.allow([Permission::Microphone])
    }

    /// The location.
    #[must_use]
    pub fn geolocation(self) -> Self {
        self.allow([Permission::Geolocation])
    }

    /// Writing to the clipboard.
    #[must_use]
    pub fn clipboard_write(self) -> Self {
        self.allow([Permission::ClipboardWrite])
    }

    /// The given permissions.
    #[must_use]
    pub fn allow(mut self, permissions: impl IntoIterator<Item = Permission>) -> Self {
        self.0.extend(permissions);
        self
    }

    /// The permissions as JSON: each permission's name with an empty object.
    #[must_use]
    pub fn to_object(&self) -> Object {
        self.0
            .iter()
            .map(|permission| (permission.value().to_owned(), Value::Object(Map::new())))
            .collect()
    }
}

/// The `_meta.ui` settings of an app resource: its content security policy, permissions,
/// sandbox domain, border preference, and libraries.
///
/// ```
/// use laravel_mcp::ui::{AppMeta, Csp, Library};
///
/// let meta = AppMeta::new()
///     .csp(Csp::new().connect_domains(["https://api.example.com"]))
///     .libraries([Library::Tailwind]);
///
/// assert_eq!(meta.to_object()["csp"]["resourceDomains"][0], "https://cdn.tailwindcss.com");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMeta {
    csp: Option<Csp>,
    permissions: Option<Permissions>,
    domain: Option<String>,
    uses_domain: bool,
    prefers_border: Option<bool>,
    libraries: Vec<Library>,
}

impl Default for AppMeta {
    fn default() -> Self {
        Self {
            csp: None,
            permissions: None,
            domain: None,
            uses_domain: true,
            prefers_border: Some(true),
            libraries: Vec::new(),
        }
    }
}

impl AppMeta {
    /// The default settings: a border, and Claude's sandbox domain for the server.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the content security policy.
    #[must_use]
    pub fn csp(mut self, csp: Csp) -> Self {
        self.csp = Some(csp);
        self
    }

    /// Set the browser permissions.
    #[must_use]
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = Some(permissions);
        self
    }

    /// Serve the app from this domain.
    #[must_use]
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self.uses_domain = true;
        self
    }

    /// Leave the domain out, for clients that pick their own.
    #[must_use]
    pub fn without_domain(mut self) -> Self {
        self.domain = None;
        self.uses_domain = false;
        self
    }

    /// Whether the app uses a domain.
    #[must_use]
    pub const fn uses_domain(&self) -> bool {
        self.uses_domain
    }

    /// Whether the client should draw a border around the app.
    #[must_use]
    pub const fn prefers_border(mut self, prefers_border: bool) -> Self {
        self.prefers_border = Some(prefers_border);
        self
    }

    /// Load these libraries, and allow their domains.
    #[must_use]
    pub fn libraries(mut self, libraries: impl IntoIterator<Item = Library>) -> Self {
        self.libraries = libraries.into_iter().collect();
        self
    }

    /// The libraries.
    #[must_use]
    pub fn get_libraries(&self) -> &[Library] {
        &self.libraries
    }

    /// The tags that load the libraries.
    #[must_use]
    pub fn library_scripts(&self) -> String {
        self.libraries
            .iter()
            .map(|library| library.script_tags().join("\n"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The settings as JSON.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut csp = self.csp.as_ref().map(Csp::to_object).unwrap_or_default();

        if !self.libraries.is_empty() {
            let mut domains: Vec<String> = csp
                .get("resourceDomains")
                .and_then(Value::as_array)
                .map(|domains| domains.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            for domain in self.libraries.iter().flat_map(|library| library.domains()) {
                if !domains.contains(&domain) {
                    domains.push(domain);
                }
            }
            csp.insert("resourceDomains".into(), domains.into());
        }

        let mut meta = Map::new();
        if !csp.is_empty() {
            meta.insert("csp".into(), Value::Object(csp));
        }
        if let Some(permissions) = self
            .permissions
            .as_ref()
            .map(Permissions::to_object)
            .filter(|p| !p.is_empty())
        {
            meta.insert("permissions".into(), Value::Object(permissions));
        }
        if let Some(domain) = &self.domain {
            meta.insert("domain".into(), domain.clone().into());
        }
        if let Some(prefers_border) = self.prefers_border {
            meta.insert("prefersBorder".into(), prefers_border.into());
        }
        meta
    }

    /// The settings as JSON, with Claude's sandbox domain for the server at `server_url` when the
    /// app uses a domain but doesn't name one.
    #[must_use]
    pub fn resolve(&self, server_url: &str) -> Object {
        let mut meta = self.to_object();

        if self.uses_domain && !meta.contains_key("domain") {
            meta.insert("domain".into(), claude_domain(server_url).into());
        }

        meta
    }
}

/// Claude's sandbox domain for a server URL: the first 32 hex digits of its SHA-256 hash, with
/// the `.claudemcpcontent.com` suffix.
#[must_use]
pub fn claude_domain(server_url: &str) -> String {
    let hash = hex::encode(Sha256::digest(server_url.as_bytes()));

    format!("{}{CLAUDE_DOMAIN_SUFFIX}", &hash[..32])
}

/// A tool's link to the app resource it renders.
///
/// ```
/// use laravel_mcp::ui::{RendersApp, Visibility};
///
/// let renders = RendersApp::new("ui://resources/weather-app").visibility([Visibility::Model]);
/// # let _ = renders;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendersApp {
    resource_uri: String,
    visibility: Vec<Visibility>,
}

impl RendersApp {
    /// Render the app resource with this URI, visible to the model and the app.
    pub fn new(resource_uri: impl Into<String>) -> Self {
        Self {
            resource_uri: resource_uri.into(),
            visibility: vec![Visibility::Model, Visibility::App],
        }
    }

    /// Render this app resource.
    pub fn resource<R: crate::Resource>(resource: &R) -> Self {
        Self::new(resource.uri())
    }

    /// Who may see the tool.
    #[must_use]
    pub fn visibility(mut self, visibility: impl IntoIterator<Item = Visibility>) -> Self {
        self.visibility = visibility.into_iter().collect();
        self
    }

    /// The tool's `_meta.ui`.
    #[must_use]
    pub fn to_object(&self) -> Object {
        let mut ui = Map::new();
        ui.insert("resourceUri".into(), self.resource_uri.clone().into());
        ui.insert(
            "visibility".into(),
            self.visibility
                .iter()
                .map(|visibility| visibility.value())
                .collect::<Vec<_>>()
                .into(),
        );
        ui
    }
}
