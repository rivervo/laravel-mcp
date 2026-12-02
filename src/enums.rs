//! The protocol's fixed values: error codes, protocol versions, `_meta` keys, extensions, request
//! headers, roles, cache scopes, and icon themes.

use std::fmt;

/// JSON-RPC and MCP error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum ErrorCode {
    /// The server received invalid JSON.
    ParseError = -32700,
    /// The JSON isn't a valid request object.
    InvalidRequest = -32600,
    /// The method doesn't exist or isn't available.
    MethodNotFound = -32601,
    /// The method's parameters are invalid.
    InvalidParams = -32602,
    /// The server failed while handling the request.
    InternalError = -32603,
    /// A mirrored request header doesn't match the request body.
    HeaderMismatch = -32020,
    /// The client lacks a capability the request needs.
    MissingRequiredClientCapability = -32021,
    /// The requested protocol version isn't supported.
    UnsupportedProtocolVersion = -32022,
}

impl ErrorCode {
    /// The code as a number.
    #[must_use]
    pub const fn value(self) -> i64 {
        self as i64
    }
}

impl From<ErrorCode> for i64 {
    fn from(code: ErrorCode) -> Self {
        code.value()
    }
}

/// The extensions a server may advertise in its capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Extension {
    /// The skills extension (`io.modelcontextprotocol/skills`).
    Skills,
    /// The MCP Apps extension (`io.modelcontextprotocol/ui`).
    Ui,
}

impl Extension {
    /// The extension's identifier.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Skills => "io.modelcontextprotocol/skills",
            Self::Ui => "io.modelcontextprotocol/ui",
        }
    }
}

/// The theme an icon is designed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconTheme {
    /// A light background.
    Light,
    /// A dark background.
    Dark,
}

impl IconTheme {
    /// The theme's name in the protocol.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The theme with the given name, if any.
    #[must_use]
    pub fn try_from_str(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// The `_meta` keys the protocol defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaKey {
    /// The protocol version a request uses.
    ProtocolVersion,
    /// The capabilities of the client that sent a request.
    ClientCapabilities,
    /// The client that sent a request.
    ClientInfo,
    /// The server that answered a request.
    ServerInfo,
    /// The subscription a notification belongs to.
    SubscriptionId,
}

impl MetaKey {
    /// The key.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::ProtocolVersion => "io.modelcontextprotocol/protocolVersion",
            Self::ClientCapabilities => "io.modelcontextprotocol/clientCapabilities",
            Self::ClientInfo => "io.modelcontextprotocol/clientInfo",
            Self::ServerInfo => "io.modelcontextprotocol/serverInfo",
            Self::SubscriptionId => "io.modelcontextprotocol/subscriptionId",
        }
    }
}

/// How a protocol version starts a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolHandshake {
    /// The `initialize` request of the legacy protocol versions.
    Initialize,
    /// The stateless `server/discover` request.
    Discovery,
}

/// The MCP protocol versions Laravel MCP knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolVersion {
    /// `2026-07-28`, the stateless protocol.
    V2026_07_28,
    /// `2025-11-25`.
    V2025_11_25,
    /// `2025-06-18`.
    V2025_06_18,
    /// `2025-03-26`.
    V2025_03_26,
    /// `2024-11-05`.
    V2024_11_05,
}

impl ProtocolVersion {
    /// The latest version.
    pub const LATEST: Self = Self::V2026_07_28;

    /// Every version, newest first.
    pub const ALL: [Self; 5] = [
        Self::V2026_07_28,
        Self::V2025_11_25,
        Self::V2025_06_18,
        Self::V2025_03_26,
        Self::V2024_11_05,
    ];

    /// The version string.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::V2026_07_28 => "2026-07-28",
            Self::V2025_11_25 => "2025-11-25",
            Self::V2025_06_18 => "2025-06-18",
            Self::V2025_03_26 => "2025-03-26",
            Self::V2024_11_05 => "2024-11-05",
        }
    }

    /// The version with the given string, if any.
    #[must_use]
    pub fn try_from_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|version| version.value() == value)
    }

    /// How the version starts a session.
    #[must_use]
    pub const fn handshake(self) -> ProtocolHandshake {
        match self {
            Self::V2026_07_28 => ProtocolHandshake::Discovery,
            _ => ProtocolHandshake::Initialize,
        }
    }

    /// The versions a server supports through per-request `_meta`.
    #[must_use]
    pub fn server_supported() -> Vec<String> {
        vec![Self::LATEST.value().to_owned()]
    }

    /// The versions a client supports.
    #[must_use]
    pub fn client_supported() -> Vec<String> {
        [Self::V2026_07_28, Self::V2025_11_25, Self::V2025_06_18]
            .map(|version| version.value().to_owned())
            .to_vec()
    }

    /// The legacy versions a server negotiates through `initialize`.
    #[must_use]
    pub fn initialize_supported() -> Vec<String> {
        [Self::V2025_11_25, Self::V2025_06_18, Self::V2025_03_26]
            .map(|version| version.value().to_owned())
            .to_vec()
    }

    /// The newest client-supported version among `versions`.
    #[must_use]
    pub fn preferred_from(versions: &[&str]) -> Option<Self> {
        let supported = Self::client_supported();

        Self::ALL.into_iter().find(|version| {
            supported.iter().any(|value| value == version.value()) && versions.contains(&version.value())
        })
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.value())
    }
}

/// The request headers the streamable HTTP transport mirrors from the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestHeader {
    /// `MCP-Protocol-Version`.
    ProtocolVersion,
    /// `Mcp-Method`.
    Method,
    /// `Mcp-Name`.
    Name,
}

impl RequestHeader {
    /// The header's name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::ProtocolVersion => "MCP-Protocol-Version",
            Self::Method => "Mcp-Method",
            Self::Name => "Mcp-Name",
        }
    }
}

/// The role a prompt message or annotation audience speaks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Role {
    /// The assistant.
    Assistant,
    /// The user.
    #[default]
    User,
}

impl Role {
    /// The role's name in the protocol.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::User => "user",
        }
    }
}

/// Who may cache a cacheable result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CacheScope {
    /// Any client.
    Public,
    /// Only the client that asked.
    #[default]
    Private,
}

impl CacheScope {
    /// The scope's name in the protocol.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}
