//! The errors of the OAuth endpoints (RFC 6749 section 5.2): a code and a fixed description.

use std::fmt;

use cove_store::StoreError;

use crate::error::Error;

/// An OAuth error as the endpoints answer it: `error` and `error_description`. The description never
/// contains a secret or input of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OAuthError {
    /// The code: `invalid_request`, `invalid_client`, `invalid_grant`, `unauthorized_client`,
    /// `unsupported_grant_type`, `invalid_scope`, `invalid_target`, `unsupported_response_type`,
    /// `access_denied` or `server_error`.
    pub code: &'static str,
    /// What is wrong, for the developer of the client.
    pub description: &'static str,
}

impl OAuthError {
    /// An error.
    pub const fn new(code: &'static str, description: &'static str) -> Self {
        Self { code, description }
    }

    /// `invalid_request`.
    pub const fn invalid_request(description: &'static str) -> Self {
        Self::new("invalid_request", description)
    }

    /// `invalid_grant`: the code or refresh token is unknown, expired, used or does not fit.
    pub const fn invalid_grant(description: &'static str) -> Self {
        Self::new("invalid_grant", description)
    }

    /// `invalid_client`.
    pub const fn invalid_client(description: &'static str) -> Self {
        Self::new("invalid_client", description)
    }

    /// `invalid_scope`.
    pub const fn invalid_scope(description: &'static str) -> Self {
        Self::new("invalid_scope", description)
    }

    /// `server_error`: the cause was logged.
    pub const fn server_error() -> Self {
        Self::new("server_error", "the server failed to handle the request")
    }
}

impl fmt::Display for OAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.description)
    }
}

impl From<StoreError> for OAuthError {
    fn from(error: StoreError) -> Self {
        tracing::error!(%error, "store error in the OAuth flow");
        Self::server_error()
    }
}

impl From<Error> for OAuthError {
    fn from(error: Error) -> Self {
        if !matches!(error, Error::Internal) {
            tracing::error!(%error, "service error in the OAuth flow");
        }
        Self::server_error()
    }
}
