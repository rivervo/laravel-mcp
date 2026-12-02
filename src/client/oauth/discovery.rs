//! Finding a resource's authorization server safely: `AuthServerDiscovery`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use laravel::http::client::{self, PendingRequest};
use serde_json::{Map, Value, json};

use super::super::error;
use super::{AuthServerMetadata, DiscoveryResult, WwwAuthenticateChallenge};

type Object = Map<String, Value>;
type Resolver = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// The largest OAuth response read: `$maxOAuthResponseSize`.
const MAX_OAUTH_RESPONSE_SIZE: usize = 1_048_576;

const NON_PUBLIC_IPV6_PREFIXES: [&str; 10] = [
    "ff",
    "2002",
    "20010000",
    "0064ff9b0001",
    "fec",
    "fed",
    "fee",
    "fef",
    "000000000000000000000000",
    "0000000000000000ffff0000",
];

static HOST_RESOLVER: RwLock<Option<Resolver>> = RwLock::new(None);

/// A response read within the size limit.
pub(crate) struct OAuthResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl OAuthResponse {
    pub(crate) fn successful(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub(crate) fn json(&self) -> Option<Object> {
        serde_json::from_slice::<Value>(&self.body)
            .ok()
            .and_then(|value| value.as_object().cloned())
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Discovers authorization servers, refusing insecure and internal endpoints:
/// `AuthServerDiscovery`.
#[derive(Clone, Default)]
pub struct AuthServerDiscovery {
    resolved: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

impl std::fmt::Debug for AuthServerDiscovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthServerDiscovery").finish_non_exhaustive()
    }
}

/// The parts of a URL discovery needs: `parse_url()`.
struct Parts {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

fn parse(url: &str) -> laravel::Result<Parts> {
    let fail = || error::oauth(format!("Unable to parse URL [{url}] during OAuth discovery."));
    let (scheme, rest) = url.split_once("://").ok_or_else(fail)?;
    if scheme.is_empty() {
        return Err(fail());
    }
    let (rest, fragment) = match rest.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment.to_owned())),
        None => (rest, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((rest, query)) => (rest, Some(query.to_owned())),
        None => (rest, None),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_owned()),
        None => (rest, String::new()),
    };
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or_else(fail)?;
        (
            format!("[{host}]"),
            after.strip_prefix(':').and_then(|port| port.parse().ok()),
        )
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
                (host.to_owned(), port.parse().ok())
            }
            _ => (authority.to_owned(), None),
        }
    };
    if host.is_empty() {
        return Err(fail());
    }
    Ok(Parts {
        scheme: scheme.to_lowercase(),
        host,
        port,
        path,
        query,
        fragment,
    })
}

fn origin_from(parts: &Parts) -> String {
    match parts.port {
        Some(port) => format!("{}://{}:{port}", parts.scheme, parts.host),
        None => format!("{}://{}", parts.scheme, parts.host),
    }
}

fn normalized_host(host: &str) -> String {
    host.trim_matches(|c| c == '[' || c == ']').to_lowercase()
}

fn is_localhost(host: &str) -> bool {
    ["localhost", "127.0.0.1", "::1"].contains(&host)
}

fn is_ip_address(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

fn is_local_name(host: &str) -> bool {
    let host = format!(".{}", host.trim_end_matches('.'));
    [".localhost", ".local", ".internal", ".test"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn uses_proxy() -> bool {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|variable| std::env::var(variable).is_ok_and(|value| !value.is_empty() && value != "0"))
}

/// PHP's `FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE | FILTER_FLAG_GLOBAL_RANGE` for IPv4.
fn ipv4_is_global(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

/// The same for IPv6.
fn ipv6_is_global(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        || (segments[0] == 0x2001 && segments[1] < 0x0200 && segments[1] != 0x0000 && segments[1] < 0x01f8)
        || segments[0] == 0x0100 && segments[1..4] == [0, 0, 0])
}

/// `isPublicAddress()`.
fn is_public_address(address: &str) -> bool {
    let Ok(ip) = address.parse::<IpAddr>() else {
        return false;
    };
    if let IpAddr::V6(v6) = ip {
        let octets = v6.octets();
        if octets[..10] == [0; 10] && octets[10..12] == [0xff, 0xff] {
            return is_public_address(&Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]).to_string());
        }
        if octets[..4] == [0x00, 0x64, 0xff, 0x9b] && octets[4..12] == [0; 8] {
            return is_public_address(&Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]).to_string());
        }
    }
    match ip {
        IpAddr::V4(v4) => {
            if !ipv4_is_global(v4) {
                return false;
            }
            let long = u32::from(v4);
            (long & 0xFFC0_0000) != 0x6440_0000 && (long & 0xF000_0000) != 0xE000_0000
        }
        IpAddr::V6(v6) => {
            if !ipv6_is_global(v6) {
                return false;
            }
            let hex = hex::encode(v6.octets());
            !NON_PUBLIC_IPV6_PREFIXES.iter().any(|prefix| hex.starts_with(prefix))
        }
    }
}

impl AuthServerDiscovery {
    /// A discovery with its own DNS answers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves hosts with `resolver` instead of DNS, as tests do: `resolveHostsUsing()`.
    pub fn resolve_hosts_using(resolver: Option<impl Fn(&str) -> Vec<String> + Send + Sync + 'static>) {
        *HOST_RESOLVER.write().expect("the host resolver") = resolver.map(|resolver| Arc::new(resolver) as Resolver);
    }

    /// `discover($resourceUrl, $resourceMetadataUrl)`.
    ///
    /// # Errors
    ///
    /// Fails for insecure, internal or mismatched endpoints, or when no metadata is found.
    pub async fn discover(
        &self,
        resource_url: &str,
        resource_metadata_url: Option<&str>,
    ) -> laravel::Result<DiscoveryResult> {
        let metadata_url = match resource_metadata_url {
            Some(url) => url.to_owned(),
            None => well_known(resource_url, "oauth-protected-resource")?,
        };
        self.require_fetchable(&metadata_url, resource_url).await?;
        let mut resource_metadata = self
            .fetch_resource_metadata(&metadata_url, resource_metadata_url.is_some())
            .await?;
        require_resource_matches(&resource_metadata, resource_url)?;
        if resource_metadata.is_empty() && resource_metadata_url.is_none() {
            resource_metadata = self.fetch_root_resource_metadata(resource_url).await?;
        }
        let issuer = match issuer_from(&resource_metadata) {
            Some(issuer) => issuer,
            None => origin_from(&parse(resource_url)?),
        };
        require_secure(&issuer)?;
        self.require_not_internal(&issuer, resource_url, true).await?;
        let server = self.fetch_metadata(&issuer).await?;
        if issuer != server.issuer {
            return Err(error::oauth(format!(
                "Authorization server issuer [{}] did not match the expected issuer [{issuer}].",
                server.issuer
            )));
        }
        require_secure(&server.authorization_endpoint)?;
        require_secure(&server.token_endpoint)?;
        self.require_not_internal(&server.authorization_endpoint, resource_url, false)
            .await?;
        self.require_not_internal(&server.token_endpoint, resource_url, true)
            .await?;
        if let Some(registration) = &server.registration_endpoint {
            require_secure(registration)?;
            self.require_not_internal(registration, resource_url, true).await?;
        }
        let scopes_supported = super::strings(resource_metadata.get("scopes_supported"));
        let resource = resource_metadata
            .get("resource")
            .and_then(Value::as_str)
            .map_or_else(|| resource_url.to_owned(), str::to_owned);
        Ok(DiscoveryResult {
            server,
            scopes_supported,
            resource: Some(resource),
        })
    }

    /// `requireAdvertised()`: the resource must name the metadata URL in its challenge.
    ///
    /// # Errors
    ///
    /// Fails when the resource doesn't advertise the URL.
    pub async fn require_advertised(
        &self,
        resource_url: &str,
        resource_metadata_url: &str,
        headers: &[(String, String)],
    ) -> laravel::Result<()> {
        self.require_fetchable(resource_metadata_url, resource_url).await?;
        if resource_metadata_url == well_known(resource_url, "oauth-protected-resource")? {
            return Ok(());
        }
        self.require_fetchable(resource_url, resource_url).await?;
        let headers: Vec<(String, String)> = headers
            .iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("Authorization") && !name.to_lowercase().starts_with("mcp-"))
            .cloned()
            .collect();
        let response = self.probe(resource_url, headers).await?;
        let advertised = WwwAuthenticateChallenge::parse(response.header("WWW-Authenticate")).resource_metadata_url;
        if ![401, 403].contains(&response.status) || advertised.as_deref() != Some(resource_metadata_url) {
            return Err(error::oauth(format!(
                "The protected resource metadata URL [{resource_metadata_url}] was not advertised by the resource [{resource_url}]."
            )));
        }
        Ok(())
    }

    /// `oAuthRequest()` and `pin()`: JSON, 5 s, no redirects, and the addresses discovery checked.
    pub(crate) fn request(&self, request: PendingRequest, url: &str) -> PendingRequest {
        let pinned: Option<(String, Vec<SocketAddr>)> = parse(url).ok().and_then(|parts| {
            let host = normalized_host(&parts.host);
            let addresses = self
                .resolved
                .lock()
                .expect("the resolved hosts")
                .get(&host)
                .cloned()
                .unwrap_or_default();
            let port = parts.port.unwrap_or(if parts.scheme == "https" { 443 } else { 80 });
            let addresses: Vec<SocketAddr> = addresses
                .iter()
                .filter_map(|address| address.parse::<IpAddr>().ok())
                .map(|ip| SocketAddr::new(ip, port))
                .collect();
            (!addresses.is_empty()).then(|| (parts.host.trim_matches(|c| c == '[' || c == ']').to_owned(), addresses))
        });
        request
            .accept_json()
            .timeout(Duration::from_secs(5))
            .configure_transport(move |transport| {
                let transport = transport
                    .redirect(client::reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(2));
                match &pinned {
                    Some((host, addresses)) => transport.resolve_to_addrs(host, addresses),
                    None => transport,
                }
            })
    }

    /// Sends a request and reads at most 1 MiB of the response.
    pub(crate) async fn send(&self, request: PendingRequest) -> laravel::Result<OAuthResponse> {
        let response = request.stream().await?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap_or_default().to_owned()))
            .collect();
        let mut chunks = response.chunks();
        let mut body = Vec::new();
        while let Some(chunk) = chunks.next().await {
            body.extend_from_slice(&chunk?);
            if body.len() > MAX_OAUTH_RESPONSE_SIZE {
                return Err(error::oauth(format!(
                    "The OAuth response exceeded {MAX_OAUTH_RESPONSE_SIZE} bytes."
                )));
            }
        }
        Ok(OAuthResponse { status, headers, body })
    }

    async fn get(&self, url: &str) -> laravel::Result<OAuthResponse> {
        self.send(self.request(client::get(url), url)).await
    }

    async fn probe(&self, resource_url: &str, headers: Vec<(String, String)>) -> laravel::Result<OAuthResponse> {
        let mut url = resource_url.to_owned();
        for _ in 0..=5 {
            let request = self
                .request(client::post(&url), &url)
                .headers(headers.clone())
                .accept("application/json, text/event-stream")
                .json(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
            let response = self.send(request).await.map_err(|_| {
                error::oauth(format!(
                    "Unable to reach the resource [{resource_url}] to verify its protected resource metadata."
                ))
            })?;
            if !(300..400).contains(&response.status) {
                return Ok(response);
            }
            let Some(location) = response.header("Location").map(str::to_owned) else {
                return Ok(response);
            };
            let next = if location.contains("://") {
                location
            } else {
                format!("{}{location}", origin_from(&parse(&url)?))
            };
            self.require_fetchable(&next, resource_url).await?;
            url = next;
        }
        Err(error::oauth(format!(
            "Unable to reach the resource [{resource_url}] to verify its protected resource metadata."
        )))
    }

    async fn fetch_resource_metadata(&self, metadata_url: &str, explicit: bool) -> laravel::Result<Object> {
        let response = self.get(metadata_url).await?;
        if !response.successful() {
            if explicit {
                return Err(error::oauth(format!(
                    "Protected resource metadata request to [{metadata_url}] failed with status [{}].",
                    response.status
                )));
            }
            return Ok(Map::new());
        }
        match response.json() {
            Some(data) => Ok(data),
            None if explicit => Err(error::oauth(format!(
                "Protected resource metadata at [{metadata_url}] did not return a valid JSON object."
            ))),
            None => Ok(Map::new()),
        }
    }

    async fn fetch_root_resource_metadata(&self, resource_url: &str) -> laravel::Result<Object> {
        let origin = origin_from(&parse(resource_url)?);
        let metadata_url = format!("{origin}/.well-known/oauth-protected-resource");
        if metadata_url == well_known(resource_url, "oauth-protected-resource")? {
            return Ok(Map::new());
        }
        self.require_fetchable(&metadata_url, resource_url).await?;
        let metadata = self.fetch_resource_metadata(&metadata_url, false).await?;
        let keep = match metadata.get("resource").and_then(Value::as_str) {
            None => true,
            Some(resource) => [resource_url.to_owned(), origin.clone(), format!("{origin}/")]
                .iter()
                .any(|allowed| allowed == resource),
        };
        Ok(if keep { metadata } else { Map::new() })
    }

    async fn fetch_metadata(&self, issuer: &str) -> laravel::Result<AuthServerMetadata> {
        for url in metadata_urls(issuer)? {
            let response = self.get(&url).await?;
            if !response.successful() {
                continue;
            }
            if let Some(metadata) = response.json() {
                return AuthServerMetadata::from_array(&metadata);
            }
        }
        Err(error::oauth(format!(
            "Unable to discover authorization server metadata from [{issuer}]."
        )))
    }

    /// `requireFetchable()`.
    ///
    /// # Errors
    ///
    /// Fails for an insecure or internal URL.
    pub async fn require_fetchable(&self, url: &str, resource_url: &str) -> laravel::Result<()> {
        require_secure(url)?;
        self.require_not_internal(url, resource_url, true).await
    }

    async fn require_not_internal(&self, url: &str, resource_url: &str, resolve: bool) -> laravel::Result<()> {
        let host = normalized_host(&parse(url)?.host);
        let refuse = || {
            error::oauth(format!(
                "OAuth endpoint [{url}] cannot use a private, internal, or unresolvable host."
            ))
        };
        if !is_localhost(&host) && !is_ip_address(&host) {
            if !resolve || (uses_proxy() && !is_local_name(&host)) {
                return Ok(());
            }
            if self.resolve(&host).await.is_empty() {
                return Err(refuse());
            }
        }
        let resource_host = normalized_host(&parse(resource_url)?.host);
        if !self.is_internal_host(&host).await || self.is_private_host(&resource_host).await {
            return Ok(());
        }
        Err(refuse())
    }

    async fn is_internal_host(&self, host: &str) -> bool {
        if is_localhost(host) {
            return true;
        }
        let addresses = if is_ip_address(host) {
            vec![host.to_owned()]
        } else {
            self.resolve(host).await
        };
        addresses.iter().any(|address| !is_public_address(address))
    }

    async fn is_private_host(&self, host: &str) -> bool {
        if is_localhost(host) {
            return true;
        }
        let addresses = if is_ip_address(host) {
            vec![host.to_owned()]
        } else {
            self.resolve(host).await
        };
        !addresses.is_empty() && !addresses.iter().any(|address| is_public_address(address))
    }

    async fn resolve(&self, host: &str) -> Vec<String> {
        if let Some(addresses) = self.resolved.lock().expect("the resolved hosts").get(host) {
            return addresses.clone();
        }
        let addresses = lookup(host).await;
        self.resolved
            .lock()
            .expect("the resolved hosts")
            .insert(host.to_owned(), addresses.clone());
        addresses
    }
}

async fn lookup(host: &str) -> Vec<String> {
    let resolver = HOST_RESOLVER.read().expect("the host resolver").clone();
    if let Some(resolver) = resolver {
        return resolver(host);
    }
    let mut addresses: Vec<String> = Vec::new();
    if let Ok(found) = tokio::net::lookup_host((host, 0)).await {
        for address in found {
            let ip = address.ip().to_string();
            if !addresses.contains(&ip) {
                addresses.push(ip);
            }
        }
    }
    addresses
}

fn require_resource_matches(metadata: &Object, resource_url: &str) -> laravel::Result<()> {
    if let Some(resource) = metadata.get("resource").and_then(Value::as_str)
        && resource != resource_url
    {
        return Err(error::oauth(format!(
            "Protected resource metadata resource [{resource}] did not match the expected resource [{resource_url}]."
        )));
    }
    Ok(())
}

fn issuer_from(metadata: &Object) -> Option<String> {
    match metadata.get("authorization_servers") {
        Some(Value::Array(servers)) if !servers.is_empty() => super::string_of(servers.first()),
        Some(Value::Object(servers)) if !servers.is_empty() => super::string_of(servers.values().next()),
        _ => None,
    }
}

fn metadata_urls(issuer: &str) -> laravel::Result<Vec<String>> {
    let parts = parse(issuer)?;
    let origin = origin_from(&parts);
    let path = parts.path.trim_end_matches('/');
    if path.is_empty() {
        return Ok(vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ]);
    }
    Ok(vec![
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}/.well-known/openid-configuration{path}"),
        format!("{origin}{path}/.well-known/openid-configuration"),
    ])
}

fn well_known(url: &str, kind: &str) -> laravel::Result<String> {
    let parts = parse(url)?;
    Ok(format!("{}/.well-known/{kind}{}", origin_from(&parts), parts.path))
}

/// `requireSecure()`.
pub(crate) fn require_secure(url: &str) -> laravel::Result<()> {
    let parts = parse(url)?;
    if parts.scheme == "https" || (parts.scheme == "http" && is_localhost(&normalized_host(&parts.host))) {
        return Ok(());
    }
    Err(error::oauth(format!(
        "OAuth endpoint [{url}] must be served over HTTPS."
    )))
}

/// The parts of a URL, for the flow: scheme, host, path, query and fragment.
pub(crate) fn url_parts(url: &str) -> Option<(String, String, String, bool, bool)> {
    let parts = parse(url).ok()?;
    Some((
        parts.scheme,
        parts.host,
        parts.path,
        parts.query.is_some(),
        parts.fragment.is_some(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses_are_told_apart() {
        assert!(is_public_address("8.8.8.8"));
        assert!(!is_public_address("10.0.0.1"));
        assert!(!is_public_address("127.0.0.1"));
        assert!(!is_public_address("169.254.169.254"));
        assert!(!is_public_address("100.64.0.1"));
        assert!(!is_public_address("224.0.0.1"));
        assert!(is_public_address("2606:4700:4700::1111"));
        assert!(!is_public_address("::ffff:10.0.0.1"));
        assert!(!is_public_address("fd00::1"));
        assert!(!is_public_address("ff02::1"));
        assert!(!is_public_address("2002::1"));
    }

    #[test]
    fn well_known_urls_keep_the_path() {
        assert_eq!(
            well_known("https://mcp.example.com/v1/mcp", "oauth-protected-resource").unwrap(),
            "https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp"
        );
        assert_eq!(
            metadata_urls("https://auth.example.com/tenant").unwrap(),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant",
                "https://auth.example.com/.well-known/openid-configuration/tenant",
                "https://auth.example.com/tenant/.well-known/openid-configuration",
            ]
        );
    }
}
