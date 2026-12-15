//! Reverse-proxy authentication for the web interface (E04.14).
//!
//! The session layer asks a [`ReverseProxyAuth`] whether a request carries the identity of a user a trusted
//! reverse proxy vouches for. The implementation (the binary, which knows the settings and the socket peer)
//! decides whom to believe; `cove_core::users::reverse_proxy` decides what the identity means. The result
//! is an ordinary session, so the CSRF token, sign-out and the session list work as after a password
//! sign-in.

use cove_core::users::reverse_proxy::{ProxyIdentity, ProxyOptions};

/// Whom the reverse proxy vouches for.
pub trait ReverseProxyAuth: Send + Sync {
    /// The identity in this request, if the request came from a trusted proxy and carries the user header.
    /// A request from any other address has no identity, whatever headers it carries.
    fn identify(&self, request: &http::request::Parts) -> Option<ProxyIdentity>;

    /// The service options (automatic account creation).
    fn options(&self) -> ProxyOptions;
}
