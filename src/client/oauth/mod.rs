//! The client's OAuth: discovery, dynamic registration, PKCE and the token requests.
//! A port of `Laravel\Mcp\Client\OAuth`.

mod discovery;
mod flow;
pub mod routes;

use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use self::discovery::AuthServerDiscovery;
pub use self::flow::{DynamicClientRegistration, OAuthClient};
pub use self::routes::{OAuthCallback, OAuthRoutes};

/// A query value of the request: `Request::query($key)`.
pub(crate) fn flow_query(request: &laravel::http::Request, key: &str) -> Option<String> {
    flow::query(request, key)
}

use super::error;

/// The OAuth settings of a web client: `OAuthConfig`.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct OAuthConfig {
    /// `client_id`, or none to register.
    pub client_id: Option<String>,
    /// `client_secret`.
    pub client_secret: Option<String>,
    /// The scope to ask for.
    pub scope: Option<String>,
    /// Where the authorization server sends the user back.
    pub redirect_uri: Option<String>,
}

impl std::fmt::Debug for OAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthConfig")
            .field("client_id", &self.client_id)
            .field("scope", &self.scope)
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

/// How the client authenticates at the token endpoint: `TokenEndpointAuthMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenEndpointAuthMethod {
    /// `none`.
    None,
    /// `client_secret_basic`.
    ClientSecretBasic,
    /// `client_secret_post`.
    ClientSecretPost,
}

impl TokenEndpointAuthMethod {
    /// The method's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ClientSecretBasic => "client_secret_basic",
            Self::ClientSecretPost => "client_secret_post",
        }
    }

    /// `tryFrom()`.
    #[must_use]
    pub fn try_from_str(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "client_secret_basic" => Some(Self::ClientSecretBasic),
            "client_secret_post" => Some(Self::ClientSecretPost),
            _ => None,
        }
    }
}

/// Tokens from the token endpoint: `TokenSet`.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenSet {
    /// The access token.
    pub access_token: String,
    /// The refresh token.
    pub refresh_token: Option<String>,
    /// When the access token expires, as a Unix timestamp.
    pub expires_at: Option<i64>,
    /// The token type, `Bearer` by default.
    pub token_type: String,
    /// The granted scope.
    pub scope: Option<String>,
    /// The client the tokens were issued to.
    pub client_id: Option<String>,
    /// The client's secret.
    pub client_secret: Option<String>,
    /// How the client authenticated.
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,
}

impl std::fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSet")
            .field("expires_at", &self.expires_at)
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

fn string_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

impl TokenSet {
    /// `TokenSet::fromResponse($data)`.
    #[must_use]
    pub fn from_response(data: &serde_json::Map<String, Value>) -> Self {
        let expires_in = data
            .get("expires_in")
            .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()));
        Self {
            access_token: string_of(data.get("access_token")).unwrap_or_default(),
            refresh_token: string_of(data.get("refresh_token")),
            expires_at: expires_in.map(|seconds| laravel::time::Timestamp::now().as_second() + seconds),
            token_type: string_of(data.get("token_type")).unwrap_or_else(|| "Bearer".into()),
            scope: string_of(data.get("scope")),
            client_id: None,
            client_secret: None,
            token_endpoint_auth_method: None,
        }
    }
}

/// A PKCE verifier and its S256 challenge: `Pkce`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    /// The verifier.
    pub verifier: String,
    /// The challenge.
    pub challenge: String,
}

impl Pkce {
    /// `Pkce::generate()`: a verifier of 64 random bytes.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 64];
        getrandom::fill(&mut bytes).expect("the operating system's random number generator");
        let verifier = base64_url(&bytes);
        let challenge = base64_url(&Sha256::digest(verifier.as_bytes()));
        Self { verifier, challenge }
    }
}

fn base64_url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A registered client: `ClientRegistration`.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientRegistration {
    /// `client_id`.
    pub client_id: String,
    /// `client_secret`.
    pub client_secret: Option<String>,
    /// How it authenticates.
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,
}

impl std::fmt::Debug for ClientRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientRegistration")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// The authorization server's metadata: `AuthServerMetadata`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthServerMetadata {
    /// `issuer`.
    pub issuer: String,
    /// `authorization_endpoint`.
    pub authorization_endpoint: String,
    /// `token_endpoint`.
    pub token_endpoint: String,
    /// `registration_endpoint`.
    pub registration_endpoint: Option<String>,
    /// `code_challenge_methods_supported`.
    pub code_challenge_methods_supported: Vec<String>,
    /// `authorization_response_iss_parameter_supported`.
    pub authorization_response_iss_parameter_supported: bool,
    /// `token_endpoint_auth_methods_supported`.
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// `client_id_metadata_document_supported`.
    pub client_id_metadata_document_supported: bool,
    /// `scopes_supported`.
    pub scopes_supported: Vec<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| string_of(Some(item)).unwrap_or_default())
            .collect(),
        Some(Value::Object(items)) => items
            .values()
            .map(|item| string_of(Some(item)).unwrap_or_default())
            .collect(),
        Some(other) => vec![string_of(Some(other)).unwrap_or_default()],
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty() && text != "0",
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(items)) => !items.is_empty(),
    }
}

impl AuthServerMetadata {
    /// `AuthServerMetadata::fromArray($data)`.
    ///
    /// # Errors
    ///
    /// Fails without the authorization and token endpoints.
    pub fn from_array(data: &serde_json::Map<String, Value>) -> laravel::Result<Self> {
        if !truthy(data.get("authorization_endpoint")) || !truthy(data.get("token_endpoint")) {
            return Err(error::oauth(
                "Authorization server metadata is missing required endpoints.",
            ));
        }
        Ok(Self {
            issuer: string_of(data.get("issuer")).unwrap_or_default(),
            authorization_endpoint: string_of(data.get("authorization_endpoint")).unwrap_or_default(),
            token_endpoint: string_of(data.get("token_endpoint")).unwrap_or_default(),
            registration_endpoint: string_of(data.get("registration_endpoint")),
            code_challenge_methods_supported: strings(data.get("code_challenge_methods_supported")),
            authorization_response_iss_parameter_supported: truthy(
                data.get("authorization_response_iss_parameter_supported"),
            ),
            token_endpoint_auth_methods_supported: strings(data.get("token_endpoint_auth_methods_supported")),
            client_id_metadata_document_supported: truthy(data.get("client_id_metadata_document_supported")),
            scopes_supported: strings(data.get("scopes_supported")),
        })
    }
}

/// What discovery found: `DiscoveryResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryResult {
    /// The authorization server.
    pub server: AuthServerMetadata,
    /// The resource's supported scopes.
    pub scopes_supported: Vec<String>,
    /// The resource identifier.
    pub resource: Option<String>,
}

/// A parsed `WWW-Authenticate` header: `WwwAuthenticateChallenge`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WwwAuthenticateChallenge {
    /// `resource_metadata`.
    pub resource_metadata_url: Option<String>,
    /// `error`.
    pub error: Option<String>,
    /// `error_description`.
    pub error_description: Option<String>,
    /// `scope`.
    pub scope: Option<String>,
}

impl WwwAuthenticateChallenge {
    /// `WwwAuthenticateChallenge::parse($header)`.
    #[must_use]
    pub fn parse(header: Option<&str>) -> Self {
        let Some(header) = header.filter(|header| !header.is_empty()) else {
            return Self::default();
        };
        let pattern = regex::Regex::new(r#"([\w-]+)\s*=\s*("[^"]*"|[^,\s]+)"#).expect("a valid pattern");
        let mut params: Vec<(String, String)> = Vec::new();
        for captures in pattern.captures_iter(header) {
            let value = &captures[2];
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            let value = value.replace("\\\"", "\"").replace("\\\\", "\\");
            let key = captures[1].to_lowercase();
            params.retain(|(existing, _)| *existing != key);
            params.push((key, value));
        }
        let get = |key: &str| {
            params
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        Self {
            resource_metadata_url: get("resource_metadata"),
            error: get("error"),
            error_description: get("error_description"),
            scope: get("scope"),
        }
    }
}
