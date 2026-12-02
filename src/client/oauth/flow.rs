//! The authorization code and client credentials flows: `OAuthClient` and
//! `DynamicClientRegistration`.

use laravel::http::client;
use laravel::http::{Redirect, Request};
use serde_json::{Map, Value, json};
use sha2::Digest;

use super::super::error;
use super::discovery::{AuthServerDiscovery, url_parts};
use super::{
    AuthServerMetadata, ClientRegistration, DiscoveryResult, OAuthConfig, Pkce, TokenEndpointAuthMethod, TokenSet,
};

/// Registers a client with the authorization server: `DynamicClientRegistration`.
#[derive(Debug, Clone, Default)]
pub struct DynamicClientRegistration {
    discovery: AuthServerDiscovery,
}

impl DynamicClientRegistration {
    /// A registration that sends requests to the hosts `discovery` checked.
    #[must_use]
    pub const fn new(discovery: AuthServerDiscovery) -> Self {
        Self { discovery }
    }

    /// `register()`.
    ///
    /// # Errors
    ///
    /// Fails when the server refuses or answers without a `client_id`.
    pub async fn register(
        &self,
        registration_endpoint: &str,
        redirect_uri: &str,
        scope: Option<&str>,
        client_name: &str,
        application_type: &str,
        token_endpoint_auth_method: TokenEndpointAuthMethod,
    ) -> laravel::Result<ClientRegistration> {
        let mut body = Map::new();
        body.insert("client_name".into(), json!(client_name));
        body.insert("redirect_uris".into(), json!([redirect_uri]));
        body.insert("grant_types".into(), json!(["authorization_code", "refresh_token"]));
        body.insert("response_types".into(), json!(["code"]));
        body.insert(
            "token_endpoint_auth_method".into(),
            json!(token_endpoint_auth_method.value()),
        );
        body.insert("application_type".into(), json!(application_type));
        if let Some(scope) = scope {
            body.insert("scope".into(), json!(scope));
        }
        let request = self
            .discovery
            .request(client::post(registration_endpoint), registration_endpoint)
            .json(Value::Object(body));
        let response = self.discovery.send(request).await?;
        if !response.successful() {
            return Err(error::oauth(format!(
                "Dynamic client registration failed with status [{}].",
                response.status
            )));
        }
        let data = response.json().unwrap_or_default();
        let Some(client_id) = super::string_of(data.get("client_id")).filter(|id| !id.is_empty() && id != "0") else {
            return Err(error::oauth(
                "Dynamic client registration response did not include a client_id.",
            ));
        };
        Ok(ClientRegistration {
            client_id,
            client_secret: super::string_of(data.get("client_secret")),
            token_endpoint_auth_method: TokenEndpointAuthMethod::try_from_str(
                &super::string_of(data.get("token_endpoint_auth_method")).unwrap_or_default(),
            ),
        })
    }
}

/// The OAuth flows of a web client: `OAuthClient`.
#[derive(Debug, Clone)]
pub struct OAuthClient {
    config: OAuthConfig,
    resource_url: String,
    resource_metadata_url: Option<String>,
    challenge_scope: Option<String>,
    discovery: AuthServerDiscovery,
    client_id_metadata_url: Option<String>,
    resource_headers: Vec<(String, String)>,
    discovered: Option<DiscoveryResult>,
    return_to: Option<String>,
}

pub(crate) fn query(request: &Request, key: &str) -> Option<String> {
    let query = request.uri().query()?;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        (decode(name) == key).then(|| decode(value))
    })
}

fn decode(text: &str) -> String {
    let bytes = text.replace('+', " ").into_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[index + 1..index + 3]), 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (byte as char).to_string(),
            b' ' => "+".to_owned(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn sha1_hex(text: &str) -> String {
    hex::encode(sha1::Sha1::digest(text.as_bytes()))
}

fn split_scope(scope: Option<&str>) -> Vec<String> {
    scope
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|value| value.trim().is_empty())
}

impl OAuthClient {
    /// `new OAuthClient(...)`.
    #[must_use]
    pub fn new(
        config: OAuthConfig,
        resource_url: String,
        resource_metadata_url: Option<String>,
        challenge_scope: Option<String>,
        client_id_metadata_url: Option<String>,
        resource_headers: Vec<(String, String)>,
    ) -> Self {
        let resource_url = resource_url.split('#').next().unwrap_or_default().to_owned();
        Self {
            config,
            resource_url,
            resource_metadata_url,
            challenge_scope,
            discovery: AuthServerDiscovery::new(),
            client_id_metadata_url,
            resource_headers,
            discovered: None,
            return_to: None,
        }
    }

    /// Uses `discovery`, as tests do.
    #[must_use]
    pub fn with_discovery(mut self, discovery: AuthServerDiscovery) -> Self {
        self.discovery = discovery;
        self
    }

    /// Where the user goes after the callback: `returnTo()`.
    #[must_use]
    pub fn return_to(&self) -> Option<&str> {
        self.return_to.as_deref()
    }

    fn session_key(&self) -> String {
        format!("mcp.oauth.{}", sha1_hex(&self.resource_url))
    }

    fn requested_scope_session_key(&self) -> String {
        format!("mcp.oauth.requested-scope.{}", sha1_hex(&self.resource_url))
    }

    async fn discover(&mut self) -> laravel::Result<DiscoveryResult> {
        if let Some(discovered) = &self.discovered {
            return Ok(discovered.clone());
        }
        let discovered = self
            .discovery
            .discover(&self.resource_url, self.resource_metadata_url.as_deref())
            .await?;
        self.discovered = Some(discovered.clone());
        Ok(discovered)
    }

    /// Sends the user to the authorization server, with PKCE, keeping the flow in the session:
    /// `redirect($returnTo)`.
    ///
    /// # Errors
    ///
    /// Fails when discovery fails, the server lacks S256 PKCE, or no client can be registered.
    pub async fn redirect(&mut self, request: &Request, return_to: Option<String>) -> laravel::Result<Redirect> {
        if let Some(metadata_url) = self.resource_metadata_url.clone() {
            self.discovery
                .require_advertised(&self.resource_url, &metadata_url, &self.resource_headers)
                .await?;
        }
        let metadata = self.discover().await?.server;
        if metadata.code_challenge_methods_supported.is_empty() {
            return Err(error::oauth(
                "The authorization server metadata does not advertise [code_challenge_methods_supported], so it does not support the required PKCE.",
            ));
        }
        if !metadata
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == "S256")
        {
            return Err(error::oauth(
                "The authorization server does not support the required S256 PKCE method.",
            ));
        }
        let mut client_id = self.config.client_id.clone();
        let mut client_secret = self.config.client_secret.clone();
        let redirect_uri = self
            .config
            .redirect_uri
            .clone()
            .ok_or_else(|| error::oauth("A redirect URI is required."))?;
        let mut token_auth_method = None;
        if client_id.is_none() {
            let registration = if self.uses_client_id_metadata_document(&metadata) {
                ClientRegistration {
                    client_id: self.client_id_metadata_url.clone().unwrap_or_default(),
                    client_secret: None,
                    token_endpoint_auth_method: None,
                }
            } else {
                self.register(request, &metadata, &redirect_uri).await?
            };
            client_id = Some(registration.client_id);
            client_secret = registration.client_secret;
            token_auth_method = registration.token_endpoint_auth_method;
        }
        let scope = self.authorization_scope(request).await?;
        let resource = self.resource_identifier().await?;
        let pkce = Pkce::generate();
        let state = laravel::str::random(40);
        let auth_method =
            token_auth_method.unwrap_or_else(|| resolve_token_auth_method(&metadata, client_secret.as_deref()));
        request.session()?.put(
            &self.session_key(),
            json!({
                "state": state,
                "verifier": pkce.verifier,
                "client_id": client_id,
                "client_secret": client_secret,
                "token_endpoint": metadata.token_endpoint,
                "token_auth_method": auth_method.value(),
                "redirect_uri": redirect_uri,
                "return_to": return_to,
                "scope": scope,
                "resource": resource,
                "issuer": metadata.issuer,
                "iss_supported": metadata.authorization_response_iss_parameter_supported,
            }),
        );
        let params = [
            ("response_type", Some("code".to_owned())),
            ("client_id", client_id),
            ("redirect_uri", Some(redirect_uri)),
            ("state", Some(state)),
            ("code_challenge", Some(pkce.challenge)),
            ("code_challenge_method", Some("S256".to_owned())),
            ("scope", scope),
            ("resource", Some(resource)),
        ];
        let query: Vec<String> = params
            .iter()
            .filter_map(|(key, value)| {
                value
                    .as_ref()
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("{key}={}", encode(value)))
            })
            .collect();
        let endpoint = &metadata.authorization_endpoint;
        let (base, existing) = match endpoint.split_once('?') {
            Some((base, existing)) => (base, Some(existing)),
            None => (endpoint.as_str(), None),
        };
        let mut all: Vec<String> = existing
            .map(|existing| {
                existing
                    .split('&')
                    .filter(|pair| !pair.is_empty())
                    .filter(|pair| {
                        let name = decode(pair.split('=').next().unwrap_or_default());
                        !params
                            .iter()
                            .any(|(key, value)| *key == name && value.as_ref().is_some_and(|value| !value.is_empty()))
                    })
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        all.extend(query);
        Ok(Redirect::to(format!("{base}?{}", all.join("&"))))
    }

    /// Exchanges client credentials for tokens: `clientCredentials()`.
    ///
    /// # Errors
    ///
    /// Fails without a `client_id`, or when the token request fails.
    pub async fn client_credentials(&mut self) -> laravel::Result<TokenSet> {
        let Some(client_id) = self.config.client_id.clone() else {
            return Err(error::oauth(
                "A client_id is required for the client_credentials grant.",
            ));
        };
        let discovered = self.discover().await?;
        let scope = self.resolve_scope().await?;
        let resource = self.resource_identifier().await?;
        let secret = self.config.client_secret.clone();
        let method = resolve_token_auth_method(&discovered.server, secret.as_deref());
        self.request_token(
            &discovered.server.token_endpoint,
            vec![
                ("grant_type", Some("client_credentials".into())),
                ("scope", scope),
                ("resource", Some(resource)),
            ],
            Some(client_id),
            secret,
            method,
        )
        .await
    }

    /// Exchanges the callback's code for tokens: `exchangeCallback()`.
    ///
    /// # Errors
    ///
    /// Fails for an error callback, a missing code, or a state or issuer that doesn't match.
    pub async fn exchange_callback(&mut self, request: &Request) -> laravel::Result<TokenSet> {
        if let Some(error) = query(request, "error").filter(|error| !error.is_empty()) {
            let description = query(request, "error_description").filter(|description| !description.is_empty());
            return Err(error::oauth(match description {
                Some(description) => format!("The authorization server returned an error [{error}]: {description}"),
                None => format!("The authorization server returned an error [{error}]."),
            }));
        }
        let Some(code) = query(request, "code").filter(|code| !code.is_empty()) else {
            return Err(error::oauth(
                "The OAuth callback did not include an authorization code.",
            ));
        };
        let state = query(request, "state").unwrap_or_default();
        let iss = query(request, "iss");
        self.exchange_authorization_code(request, &code, &state, iss.as_deref())
            .await
    }

    /// Exchanges a refresh token: `refreshCredentials()`.
    ///
    /// # Errors
    ///
    /// Fails when the token request fails.
    pub async fn refresh_credentials(
        &mut self,
        refresh_token: &str,
        client_id: Option<String>,
        client_secret: Option<String>,
        auth_method: Option<TokenEndpointAuthMethod>,
    ) -> laravel::Result<TokenSet> {
        let discovered = self.discover().await?;
        let client_id = client_id.or_else(|| self.config.client_id.clone());
        let client_secret = client_secret.or_else(|| self.config.client_secret.clone());
        let auth_method =
            auth_method.unwrap_or_else(|| resolve_token_auth_method(&discovered.server, client_secret.as_deref()));
        let resource = self.resource_identifier().await?;
        let mut token = self
            .request_token(
                &discovered.server.token_endpoint,
                vec![
                    ("grant_type", Some("refresh_token".into())),
                    ("refresh_token", Some(refresh_token.to_owned())),
                    ("scope", self.config.scope.clone()),
                    ("resource", Some(resource)),
                ],
                client_id.clone(),
                client_secret.clone(),
                auth_method,
            )
            .await?;
        token.client_id = client_id;
        token.client_secret = client_secret;
        token.token_endpoint_auth_method = Some(auth_method);
        Ok(token)
    }

    async fn exchange_authorization_code(
        &mut self,
        request: &Request,
        code: &str,
        state: &str,
        iss: Option<&str>,
    ) -> laravel::Result<TokenSet> {
        let session = request.session()?;
        let Some(stored) = session.get::<Map<String, Value>>(&self.session_key()) else {
            return Err(error::oauth("No pending OAuth authorization was found in the session."));
        };
        let text = |key: &str| stored.get(key).and_then(Value::as_str).map(str::to_owned);
        if text("state").is_none_or(|stored| stored != state) {
            return Err(error::oauth(
                "The OAuth state parameter did not match. Possible CSRF attempt.",
            ));
        }
        validate_issuer(&stored, iss)?;
        self.return_to = text("return_to").filter(|url| !url.is_empty());
        session.forget(&self.session_key());
        let client_id = text("client_id").unwrap_or_default();
        let client_secret = super::string_of(stored.get("client_secret"));
        let token_endpoint = text("token_endpoint").unwrap_or_default();
        self.discovery
            .require_fetchable(&token_endpoint, &self.resource_url)
            .await?;
        let auth_method = TokenEndpointAuthMethod::try_from_str(&text("token_auth_method").unwrap_or_default())
            .unwrap_or(TokenEndpointAuthMethod::ClientSecretPost);
        let resource = text("resource").unwrap_or_else(|| self.resource_url.clone());
        let mut token = self
            .request_token(
                &token_endpoint,
                vec![
                    ("grant_type", Some("authorization_code".into())),
                    ("code", Some(code.to_owned())),
                    ("redirect_uri", Some(text("redirect_uri").unwrap_or_default())),
                    ("code_verifier", Some(text("verifier").unwrap_or_default())),
                    ("resource", Some(resource)),
                ],
                Some(client_id.clone()),
                client_secret.clone(),
                auth_method,
            )
            .await?;
        token.client_id = Some(client_id);
        token.client_secret = client_secret;
        token.token_endpoint_auth_method = Some(auth_method);
        if let Some(scope) = text("scope").filter(|scope| !scope.trim().is_empty()) {
            session.put(&self.requested_scope_session_key(), scope);
        }
        Ok(token)
    }

    fn uses_client_id_metadata_document(&self, metadata: &AuthServerMetadata) -> bool {
        let Some(url) = self
            .client_id_metadata_url
            .as_deref()
            .filter(|_| metadata.client_id_metadata_document_supported)
        else {
            return false;
        };
        let Some((scheme, host, path, has_query, has_fragment)) = url_parts(url) else {
            return false;
        };
        if scheme != "https" || path.is_empty() || path == "/" || has_query || has_fragment {
            return false;
        }
        is_publicly_resolvable(&host)
    }

    async fn register(
        &mut self,
        request: &Request,
        metadata: &AuthServerMetadata,
        redirect_uri: &str,
    ) -> laravel::Result<ClientRegistration> {
        let Some(endpoint) = metadata.registration_endpoint.clone() else {
            return Err(error::oauth(
                "No client_id was configured, no https client ID metadata document URL is available, and the authorization server does not support dynamic client registration.",
            ));
        };
        let scope = self.authorization_scope(request).await?;
        DynamicClientRegistration::new(self.discovery.clone())
            .register(
                &endpoint,
                redirect_uri,
                scope.as_deref(),
                "Laravel MCP Client",
                application_type(redirect_uri),
                resolve_token_auth_method(metadata, Some("confidential")),
            )
            .await
    }

    async fn request_token(
        &self,
        token_endpoint: &str,
        params: Vec<(&str, Option<String>)>,
        client_id: Option<String>,
        client_secret: Option<String>,
        auth_method: TokenEndpointAuthMethod,
    ) -> laravel::Result<TokenSet> {
        let mut form: Vec<(String, String)> = params
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value)))
            .collect();
        match auth_method {
            TokenEndpointAuthMethod::ClientSecretBasic => {}
            TokenEndpointAuthMethod::ClientSecretPost => {
                form.extend(client_id.clone().map(|id| ("client_id".to_owned(), id)));
                form.extend(client_secret.clone().map(|secret| ("client_secret".to_owned(), secret)));
            }
            TokenEndpointAuthMethod::None => form.extend(client_id.clone().map(|id| ("client_id".to_owned(), id))),
        }
        let mut request = self
            .discovery
            .request(client::post(token_endpoint), token_endpoint)
            .form(form);
        if auth_method == TokenEndpointAuthMethod::ClientSecretBasic {
            request = request.basic_auth(client_id.unwrap_or_default(), client_secret.unwrap_or_default());
        }
        let response = self.discovery.send(request).await?;
        if !response.successful() {
            return Err(error::oauth(format!(
                "Token request to [{token_endpoint}] failed with status [{}].",
                response.status
            )));
        }
        let data = response.json().unwrap_or_default();
        if super::string_of(data.get("access_token")).is_none_or(|token| token.is_empty() || token == "0") {
            return Err(error::oauth("The token response did not include an access_token."));
        }
        Ok(TokenSet::from_response(&data))
    }

    async fn resolve_scope(&mut self) -> laravel::Result<Option<String>> {
        let supported = self.discover().await?.scopes_supported.join(" ").trim().to_owned();
        Ok(Some(if !blank(self.challenge_scope.as_deref()) {
            self.challenge_scope.clone().unwrap_or_default()
        } else if !blank(self.config.scope.as_deref()) {
            self.config.scope.clone().unwrap_or_default()
        } else if !supported.is_empty() {
            supported
        } else {
            "mcp:use".to_owned()
        }))
    }

    async fn authorization_scope(&mut self, request: &Request) -> laravel::Result<Option<String>> {
        let mut scopes = split_scope(self.resolve_scope().await?.as_deref());
        if !blank(self.challenge_scope.as_deref()) {
            let requested = request
                .session()
                .ok()
                .and_then(|session| session.get::<String>(&self.requested_scope_session_key()));
            let mut all = split_scope(requested.as_deref());
            all.extend(scopes);
            scopes = all;
        }
        if !scopes.is_empty()
            && blank(self.config.scope.as_deref())
            && self
                .discover()
                .await?
                .server
                .scopes_supported
                .iter()
                .any(|scope| scope == "offline_access")
        {
            scopes.push("offline_access".to_owned());
        }
        let mut unique: Vec<String> = Vec::new();
        for scope in scopes {
            if !unique.contains(&scope) {
                unique.push(scope);
            }
        }
        Ok((!unique.is_empty()).then(|| unique.join(" ")))
    }

    async fn resource_identifier(&mut self) -> laravel::Result<String> {
        Ok(self
            .discover()
            .await?
            .resource
            .unwrap_or_else(|| self.resource_url.clone()))
    }
}

/// `resolveTokenAuthMethod()`.
fn resolve_token_auth_method(metadata: &AuthServerMetadata, client_secret: Option<&str>) -> TokenEndpointAuthMethod {
    if blank(client_secret) {
        return TokenEndpointAuthMethod::None;
    }
    let supported = &metadata.token_endpoint_auth_methods_supported;
    if !supported.is_empty()
        && !supported
            .iter()
            .any(|method| method == TokenEndpointAuthMethod::ClientSecretPost.value())
        && supported
            .iter()
            .any(|method| method == TokenEndpointAuthMethod::ClientSecretBasic.value())
    {
        return TokenEndpointAuthMethod::ClientSecretBasic;
    }
    TokenEndpointAuthMethod::ClientSecretPost
}

/// `applicationType()`.
fn application_type(redirect_uri: &str) -> &'static str {
    match url_parts(redirect_uri) {
        Some((_, host, ..)) if ["localhost", "127.0.0.1", "[::1]", "::1"].contains(&host.as_str()) => "native",
        _ => "web",
    }
}

/// `isPubliclyResolvable()`.
fn is_publicly_resolvable(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']').to_lowercase();
    if host.is_empty() || host == "localhost" {
        return false;
    }
    if [".test", ".local", ".localhost", ".internal", ".invalid", ".example"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return false;
    }
    match host.parse::<std::net::IpAddr>() {
        Err(_) => true,
        Ok(std::net::IpAddr::V4(ip)) => {
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.octets()[0] == 0
                || ip.octets()[0] >= 240)
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// `validateIssuer()`.
fn validate_issuer(stored: &Map<String, Value>, iss: Option<&str>) -> laravel::Result<()> {
    let expected = stored.get("issuer").and_then(Value::as_str).unwrap_or_default();
    if let Some(iss) = iss {
        if expected.is_empty() || expected != iss {
            return Err(error::oauth(
                "The OAuth issuer (iss) parameter did not match the expected issuer. Possible mix-up attack.",
            ));
        }
        return Ok(());
    }
    if super::truthy(stored.get("iss_supported")) {
        return Err(error::oauth(
            "The authorization response is missing the required iss parameter.",
        ));
    }
    Ok(())
}
