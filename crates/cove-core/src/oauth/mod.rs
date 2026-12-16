//! OAuth 2.1 authorization server (E03.14) and the management of applications and grants (E03.17).
//!
//! MCP clients (and any other OAuth client) obtain access tokens for a user with the authorization code
//! flow. The tokens are ordinary access tokens ([`crate::tokens`]): the MCP endpoint and every other
//! interface accept them and check their scopes exactly like tokens a user created by hand. This module
//! adds what the flow needs around them.
//!
//! # Concepts
//!
//! - An **application** ([`applications`]) is a registered client: public or confidential, owned by a user,
//!   an organization or the instance, with exact redirect URIs. A confidential client has a secret, shown
//!   once and stored as a hash.
//! - A **grant** ([`grants`]) is what one user consented to for one application: scopes and an optional
//!   restriction to repositories. Revoking it deletes every token issued under it at once.
//! - The **flow** ([`flow`]): [`flow::begin_authorization`] checks the request and stores it until the user
//!   decides on the consent page ([`flow::pending_authorization`], [`flow::decide_authorization`]);
//!   approving issues a single-use authorization code; [`flow::issue_tokens`] exchanges the code (or a
//!   refresh token) for an access token and a refresh token; [`flow::revoke`] is RFC 7009.
//!
//! # Security properties (RFC 9700, OAuth 2.1)
//!
//! - **PKCE** with `S256` is required of public clients; `plain` is refused. A confidential client (it authenticates
//!   with its secret) may leave out PKCE and `scope`, as plain OAuth 2.0 clients such as Woodpecker do; its
//!   scope is then `read:user read:organization write:repository`.
//! - **Redirect URIs** are matched exactly against the registered ones (loopback IP literals may differ in
//!   the port, RFC 8252). A request with an unknown client or redirect URI is never redirected; every
//!   other error goes to the registered URI with the client's `state` and the issuer (RFC 9207).
//! - **Codes** live [`CODE_LIFETIME`], are single use and bound to the client, the redirect URI and the
//!   challenge. A second use of a code revokes the grant made from it (and with it every token).
//!   A wrong verifier, client or redirect URI burns the code.
//! - **Refresh tokens** rotate on every use. Presenting a rotated one means it leaked: the whole grant is
//!   revoked. A refresh may narrow the scopes, never widen them.
//! - **Secrets** (client secret, request id, code, refresh token, access token) have 190+ bits of
//!   randomness, are stored as SHA-256 hashes, compared in constant time where compared and never logged.
//! - **Consent** is bound to the signed-in user who made the request, expires after [`REQUEST_LIFETIME`] and
//!   is single use. The browser side checks CSRF (`cove-auth-web`).
//! - **Resource indicators** (RFC 8707): a `resource` that is not this instance (or its MCP endpoint) is
//!   refused with `invalid_target`.
//!
//! Who may do what with applications and grants is decided in `policy.rs`; the forms of redirect URIs and
//! PKCE values in `rules.rs`.

pub mod applications;
pub(crate) mod clients;
mod error;
pub mod flow;
pub mod grants;
mod metadata;
pub mod oidc;
mod policy;
mod resource;
mod rules;
mod secret;

use std::time::Duration;

pub use self::applications::{
    ApplicationInfo, ApplicationOwner, ApplicationQuery, CreateApplication, CreatedApplication, OwnerInfo,
    OwnerKind, UpdateApplication, create_application, delete_application, get_application, list_applications,
    rotate_application_secret, update_application,
};
pub use self::clients::{
    ClientMetadataFetcher, FetchFailure, FetchedDocument, METADATA_DOCUMENT_MAX_BYTES, RegisterClient,
    RegisteredClient, UNUSED_LIFETIME, is_metadata_client_id, metadata_documents_supported,
    purge_unused_clients, register_client, registration_enabled,
};
pub use self::error::OAuthError;
pub use self::flow::{
    AuthorizeFailure, AuthorizeRequest, ClientCredentials, Decision, DecisionOutcome, IssuedTokens,
    PendingAuthorization, TokenRequest, begin_authorization, decide_authorization, issue_tokens,
    pending_authorization, revoke,
};
pub use self::grants::{GrantApplication, GrantInfo, GrantQuery, get_grant, list_grants, revoke_grant};
pub use self::metadata::{
    authorization_server_metadata, authorization_server_metadata_for, issuer, metadata_path, supported_scopes,
};
pub use self::oidc::{IdToken, IdentityScopes, KeyInfo, UserinfoError};
pub use self::resource::{canonical_resource, mcp_resource};
pub use self::rules::{APPLICATION_NAME_MAX_LEN, REDIRECT_URI_MAX_LEN, REDIRECT_URIS_MAX};
pub use self::secret::{AuthorizationCode, ClientSecret, RefreshSecret};

/// Gitea's path of the authorization endpoint.
pub const AUTHORIZE_PATH: &str = "/login/oauth/authorize";
/// Gitea's path of the token endpoint.
pub const TOKEN_PATH: &str = "/login/oauth/access_token";
/// The path of the revocation endpoint (RFC 7009).
pub const REVOKE_PATH: &str = "/login/oauth/revoke";
/// The path of the dynamic client registration endpoint (RFC 7591).
pub const REGISTER_PATH: &str = "/login/oauth/register";
/// The path of the authorization server metadata (RFC 8414), for an issuer without a path.
pub const METADATA_PATH: &str = "/.well-known/oauth-authorization-server";

/// An authorization request waits this long for the user's decision.
pub const REQUEST_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// An authorization code is valid this long.
pub const CODE_LIFETIME: Duration = Duration::from_secs(60);
/// An access token is valid this long; the refresh token gets a new one.
pub const ACCESS_TOKEN_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// A refresh token is valid this long (and is replaced by a new one every time it is used).
pub const REFRESH_TOKEN_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// An expired code stays this long, so its reuse is still recognized.
const CODE_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
/// The most repositories one authorization request may restrict the grant to.
pub const GRANT_REPOSITORIES_MAX: usize = 100;
