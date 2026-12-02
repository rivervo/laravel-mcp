//! The `mcp:start`, `mcp:inspector`, and `make:mcp-*` commands.

use std::path::{Path, PathBuf};

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::str::Str;
use serde_json::json;

use crate::registrar::{Mcp, RegisteredServer, WebServer};

/// Start the MCP Server for a given handle
#[command("mcp:start")]
pub async fn start(
    /// The handle of the MCP server to start.
    handle: String,
    console: &mut Console,
    registry: Inject<Mcp>,
) -> laravel::Result<u8> {
    let Some(server) = registry.get_local_server(&handle) else {
        console.error(format!(
            "MCP Server with name [{handle}] not found. Did you register it using [Mcp::local()]?"
        ));

        return Ok(1);
    };

    crate::transport::run_stdio(server).await?;

    Ok(0)
}

/// Open the MCP Inspector tool to debug and test MCP Servers
#[command("mcp:inspector")]
pub async fn inspector(
    /// The handle or route of the MCP server to inspect.
    handle: String,
    /// The host the inspector should bind to
    #[arg(long)]
    host: Option<String>,
    /// The port the inspector should bind to
    #[arg(long)]
    port: Option<String>,
    console: &mut Console,
    registry: Inject<Mcp>,
) -> laravel::Result<u8> {
    console.info(format!("Starting the MCP Inspector for server [{handle}]"));

    let servers = registry.servers();
    if servers.is_empty() {
        console.error("No MCP servers found. Please run `laravel make:mcp-server [name]`");

        return Ok(1);
    }

    let mut local = registry.get_local_server(&handle).map(|_| handle.clone());
    let mut web: Option<WebServer> = registry.get_web_server(&handle).cloned();

    if servers.len() == 1 {
        match &servers[0].1 {
            RegisteredServer::Local(name) => {
                local = Some(name.clone());
                web = None;
            }
            RegisteredServer::Web(server) => {
                local = None;
                web = Some(server.clone());
            }
        }
    }

    if local.is_none() && web.is_none() {
        let available: Vec<String> = servers.iter().map(|(name, _)| format!("[{name}]")).collect();
        console.error(format!(
            "MCP Server with name [{handle}] not found. Available servers: {}",
            available.join(", ")
        ));

        return Ok(1);
    }

    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(host) = host {
        env.push(("HOST".into(), host));
    }
    if let Some(port) = port {
        env.push(("CLIENT_PORT".into(), port));
    }

    let mut guidance: Vec<(&str, String)> = Vec::new();
    let mut server_config = if let Some(local) = local {
        let binary = std::env::current_exe().map_or_else(
            |_| "laravel".to_owned(),
            |path| path.to_string_lossy().replace('\\', "/"),
        );

        guidance.push(("Transport Type", "STDIO".into()));
        guidance.push(("Command", binary.clone()));
        guidance.push(("Arguments", format!("mcp:start {local}")));

        json!({ "type": "stdio", "command": binary, "args": ["mcp:start", local] })
    } else {
        let server = web.expect("a web server was found");
        let Some(url) = server_url(&server, console).await? else {
            console.error("Every route parameter needs a value to inspect this server");

            return Ok(1);
        };

        if url.starts_with("https://") {
            env.push(("NODE_TLS_REJECT_UNAUTHORIZED".into(), "0".into()));
        }

        guidance.push(("Transport Type", "Streamable HTTP".into()));
        guidance.push(("URL", url.clone()));
        guidance.push((
            "Secure",
            "Your project must be accessible on HTTP for this to work due to how node manages SSL trust".into(),
        ));

        json!({ "type": "http", "url": url })
    };
    server_config["protocolEra"] = "modern".into();

    let config_path = std::env::temp_dir().join(format!("mcp-inspector-{}", random_suffix()));
    let config = json!({ "mcpServers": { handle.clone(): server_config } });
    if std::fs::write(&config_path, serde_json::to_string_pretty(&config)?).is_err() {
        console.error("Unable to write the MCP Inspector configuration file.");

        return Ok(1);
    }

    guidance.push(("Protocol Era", "modern".into()));
    guidance.push(("Config", config_path.display().to_string()));

    for (key, value) in &guidance {
        console.info(format!("{key} => {value}"));
    }
    console.new_line();

    let status = tokio::process::Command::new("npx")
        .arg("@modelcontextprotocol/inspector")
        .arg("--config")
        .arg(&config_path)
        .envs(env)
        .status()
        .await;

    match status {
        Ok(status) if status.success() => Ok(0),
        Ok(status) => {
            console.error(format!(
                "Failed to start MCP Inspector: the inspector exited with {status}."
            ));
            Ok(1)
        }
        Err(error) => {
            console.error(format!("Failed to start MCP Inspector: {error}"));
            Ok(1)
        }
    }
}

/// The URL of a web server, asking for the value of each route parameter. `None` when a
/// required parameter is left blank.
async fn server_url(server: &WebServer, console: &mut Console) -> laravel::Result<Option<String>> {
    let mut uri = server.uri().to_owned();

    for name in server.parameter_names() {
        let value = console
            .ask(format!("What is the value for the [{name}] route parameter?"))
            .default("")
            .await?;
        let value = value.trim();

        let optional = uri.contains(&format!("{{{name}?}}"));
        if value.is_empty() && !optional {
            return Ok(None);
        }

        for pattern in [format!("{{{name}}}"), format!("{{{name}?}}"), format!("{{*{name}}}")] {
            uri = uri.replace(&pattern, value);
        }
    }

    let uri = uri.replace("//", "/");
    let root = laravel::config().app.url.clone();

    Ok(Some(format!(
        "{}{}",
        root.trim_end_matches('/'),
        uri.trim_end_matches('/')
    )))
}

fn random_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    format!("{:x}{:x}", std::process::id(), nanos)
}

/// What a `make:mcp-*` command generates.
struct Generator {
    kind: &'static str,
    directory: &'static str,
    stub: &'static str,
    default_stub: &'static str,
}

impl Generator {
    /// The class's segments, such as `["Admin", "WeatherTool"]` for `Admin/WeatherTool`.
    fn segments(name: &str) -> Vec<String> {
        name.replace('\\', "/")
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| segment.trim_end_matches(".rs").studly())
            .collect()
    }

    fn path(&self, segments: &[String]) -> PathBuf {
        let base = laravel::config().app.base_path.clone();
        let mut path = base.join("src/mcp").join(self.directory);
        for segment in &segments[..segments.len().saturating_sub(1)] {
            path = path.join(segment.snake());
        }
        path.join(format!(
            "{}.rs",
            segments.last().map(|class| class.snake()).unwrap_or_default()
        ))
    }

    fn stub(&self) -> String {
        let custom = laravel::config().app.base_path.join("stubs").join(self.stub);

        std::fs::read_to_string(custom).unwrap_or_else(|_| self.default_stub.to_owned())
    }

    fn generate(
        &self,
        name: &str,
        force: bool,
        console: &mut Console,
        replacements: &[(&str, String)],
    ) -> laravel::Result<Option<PathBuf>> {
        let segments = Self::segments(name);
        let Some(class) = segments.last().cloned() else {
            console.error("The name is invalid.");
            return Ok(None);
        };

        let path = self.path(&segments);
        if path.exists() && !force {
            console.error(format!("{} already exists.", self.kind));
            return Ok(None);
        }

        let mut contents = self.stub().replace("{{ class }}", &class);
        for (placeholder, value) in replacements {
            contents = contents.replace(placeholder, value);
        }

        write(&path, &contents)?;
        console.info(format!("{} [{}] created successfully.", self.kind, path.display()));
        console.line(format!(
            "Declare the module with `mod` in `src/mcp`, then register `{class}` with a server."
        ));

        Ok(Some(path))
    }
}

fn write(path: &Path, contents: &str) -> laravel::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)?;
    Ok(())
}

const SERVER: Generator = Generator {
    kind: "Server",
    directory: "servers",
    stub: "mcp-server.stub",
    default_stub: include_str!("../stubs/mcp-server.stub"),
};

const TOOL: Generator = Generator {
    kind: "Tool",
    directory: "tools",
    stub: "mcp-tool.stub",
    default_stub: include_str!("../stubs/mcp-tool.stub"),
};

const PROMPT: Generator = Generator {
    kind: "Prompt",
    directory: "prompts",
    stub: "mcp-prompt.stub",
    default_stub: include_str!("../stubs/mcp-prompt.stub"),
};

const RESOURCE: Generator = Generator {
    kind: "Resource",
    directory: "resources",
    stub: "mcp-resource.stub",
    default_stub: include_str!("../stubs/mcp-resource.stub"),
};

const APP_RESOURCE: Generator = Generator {
    kind: "AppResource",
    directory: "resources",
    stub: "mcp-app-resource.stub",
    default_stub: include_str!("../stubs/mcp-app-resource.stub"),
};

const SKILL: Generator = Generator {
    kind: "Skill",
    directory: "skills",
    stub: "mcp-skill.stub",
    default_stub: include_str!("../stubs/mcp-skill.stub"),
};

fn custom_or(stub: &str, default: &str) -> String {
    let custom = laravel::config().app.base_path.join("stubs").join(stub);

    std::fs::read_to_string(custom).unwrap_or_else(|_| default.to_owned())
}

fn exit(generated: Option<PathBuf>) -> u8 {
    u8::from(generated.is_none())
}

/// Create a new MCP server class
#[command("make:mcp-server")]
pub async fn make_server(
    /// The name of the server.
    name: String,
    /// Create the class even if the server already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let class = Generator::segments(&name).last().cloned().unwrap_or_default();
    let display = display_name(&class);

    Ok(exit(SERVER.generate(
        &name,
        force,
        console,
        &[("{{ serverDisplayName }}", display)],
    )?))
}

/// A class name with spaces before its capitals, such as `Weather Server`.
fn display_name(class: &str) -> String {
    let mut display = String::new();
    for (index, character) in class.chars().enumerate() {
        if index > 0 && character.is_ascii_uppercase() {
            display.push(' ');
        }
        display.push(character);
    }
    display.trim().to_owned()
}

/// Create a new MCP tool class
#[command("make:mcp-tool")]
pub async fn make_tool(
    /// The name of the tool.
    name: String,
    /// Create the class even if the tool already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let class = Generator::segments(&name).last().cloned().unwrap_or_default();

    Ok(exit(TOOL.generate(
        &name,
        force,
        console,
        &[("{{ title }}", class.headline())],
    )?))
}

/// Create a new MCP prompt class
#[command("make:mcp-prompt")]
pub async fn make_prompt(
    /// The name of the prompt.
    name: String,
    /// Create the class even if the prompt already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    Ok(exit(PROMPT.generate(&name, force, console, &[])?))
}

/// Create a new MCP resource class
#[command("make:mcp-resource")]
pub async fn make_resource(
    /// The name of the resource.
    name: String,
    /// Create the class even if the resource already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    Ok(exit(RESOURCE.generate(&name, force, console, &[])?))
}

/// Create a new MCP app resource class and its view
#[command("make:mcp-app-resource")]
pub async fn make_app_resource(
    /// The name of the app resource.
    name: String,
    /// Create the class even if the resource already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let kebab: Vec<String> = Generator::segments(&name)
        .iter()
        .map(|segment| segment.kebab())
        .collect();
    let view = format!("mcp.{}", kebab.join("."));

    let Some(_) = APP_RESOURCE.generate(&name, force, console, &[("{{ view }}", view)])? else {
        return Ok(1);
    };

    let view_path = laravel::config()
        .app
        .resource_path(format!("views/mcp/{}.html", kebab.join("/")));
    if view_path.exists() && !force {
        console.warn(format!("View [{}] already exists.", view_path.display()));
        return Ok(0);
    }

    write(
        &view_path,
        &custom_or(
            "mcp-app-resource.view.stub",
            include_str!("../stubs/mcp-app-resource.view.stub"),
        ),
    )?;
    console.info(format!("View [{}] created successfully.", view_path.display()));

    Ok(0)
}

/// Create a new MCP skill class and SKILL.md file
#[command("make:mcp-skill")]
pub async fn make_skill(
    /// The name of the skill.
    name: String,
    /// Create the class and SKILL.md even if the skill already exists
    #[arg(short, long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let class = Generator::segments(&name).last().cloned().unwrap_or_default();
    let skill = class.kebab().slug();

    if skill.chars().count() > 64 {
        console.error(format!(
            "The skill name [{skill}] must not be longer than 64 characters."
        ));
        return Ok(1);
    }

    let Some(_) = SKILL.generate(&name, force, console, &[("{{ path }}", format!("skills/{skill}"))])? else {
        return Ok(1);
    };

    let path = laravel::config().app.resource_path(format!("skills/{skill}/SKILL.md"));
    if path.exists() && !force {
        console.warn(format!("Skill file [{}] already exists.", path.display()));
        return Ok(0);
    }

    let contents = custom_or("mcp-skill.md.stub", include_str!("../stubs/mcp-skill.md.stub"))
        .replace("{{ name }}", &skill)
        .replace("{{ title }}", &class.headline());
    write(&path, &contents)?;
    console.info(format!("Skill file [{}] created successfully.", path.display()));

    Ok(0)
}
