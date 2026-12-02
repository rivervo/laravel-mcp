//! The client's errors: `ClientException` and its subclasses.

use std::fmt;

use super::oauth::WwwAuthenticateChallenge;

/// An error of the MCP client: `Laravel\Mcp\Exceptions\ClientException` and the
/// `Laravel\Mcp\Client\Exceptions` that extend it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// `ClientException`.
    Client(String),
    /// `TransportException`: the transport couldn't carry the request.
    Transport(String),
    /// `TimeoutException`: the server didn't answer in time. A transport error too.
    Timeout(String),
    /// `SessionExpiredException`: the server forgot the session.
    SessionExpired(String),
    /// `OAuthException`.
    OAuth(String),
    /// `AuthorizationRequiredException`: the server wants a token. An OAuth error too.
    AuthorizationRequired {
        /// The message.
        message: String,
        /// The `WWW-Authenticate` challenge, if the server sent one.
        challenge: Option<WwwAuthenticateChallenge>,
    },
}

impl ClientError {
    /// Whether it's a `TransportException`, a timeout included.
    #[must_use]
    pub const fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_) | Self::Timeout(_))
    }

    /// Whether it's an `OAuthException`, an authorization requirement included.
    #[must_use]
    pub const fn is_oauth(&self) -> bool {
        matches!(self, Self::OAuth(_) | Self::AuthorizationRequired { .. })
    }

    /// The challenge's `resource_metadata` URL: `AuthorizationRequiredException::resourceMetadataUrl()`.
    #[must_use]
    pub fn resource_metadata_url(&self) -> Option<&str> {
        match self {
            Self::AuthorizationRequired {
                challenge: Some(challenge),
                ..
            } => challenge.resource_metadata_url.as_deref(),
            _ => None,
        }
    }

    /// The challenge's scope: `AuthorizationRequiredException::scope()`.
    #[must_use]
    pub fn scope(&self) -> Option<&str> {
        match self {
            Self::AuthorizationRequired {
                challenge: Some(challenge),
                ..
            } => challenge.scope.as_deref(),
            _ => None,
        }
    }

    /// The query to send the user to the connect route with: `AuthorizationRequiredException::query()`.
    #[must_use]
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        if let Some(url) = self.resource_metadata_url().filter(|url| !url.is_empty()) {
            query.push(("resource_metadata", url.to_owned()));
        }
        if let Some(scope) = self.scope().filter(|scope| !scope.is_empty()) {
            query.push(("scope", scope.to_owned()));
        }
        query
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Client(message)
            | Self::Transport(message)
            | Self::Timeout(message)
            | Self::SessionExpired(message)
            | Self::OAuth(message)
            | Self::AuthorizationRequired { message, .. } => message,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ClientError {}

pub(crate) fn client(message: impl Into<String>) -> laravel::Error {
    ClientError::Client(message.into()).into()
}

pub(crate) fn oauth(message: impl Into<String>) -> laravel::Error {
    ClientError::OAuth(message.into()).into()
}

/// The [`ClientError`] inside a [`laravel::Error`], if it is one.
pub(crate) fn of(error: &laravel::Error) -> Option<&ClientError> {
    error.downcast_ref::<ClientError>()
}
