//! The authorization code flow: the authorization request and the user's decision, the token endpoint
//! (authorization code and refresh token grants) and revocation (RFC 7009). See the module documentation of
//! [`crate::oauth`] for the security properties.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::ids::{ApplicationId, GrantId, RepoId, UserId};
use cove_store::oauth::{self as store, ApplicationAuth, NewCode, NewGrant, NewRequest};
use cove_store::users as user_store;
use subtle::ConstantTimeEq;

use super::error::OAuthError;
use super::oidc::{self, IdToken, IdTokenInput, IdentityScopes};
use super::rules::{self, STATE_MAX_LEN};
use super::secret::{self, AuthorizationCode, RefreshSecret};
use super::{
    ACCESS_TOKEN_LIFETIME, CODE_KEEP, CODE_LIFETIME, GRANT_REPOSITORIES_MAX, REFRESH_TOKEN_LIFETIME,
    REQUEST_LIFETIME,
};
use crate::actor::{Actor, Scopes, UserActor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::{self, RepoRef};
use crate::tokens::{self, NewTokenInput, TokenSecret, hash_secret};
use crate::uow::UnitOfWork;

fn after(now: Timestamp, span: Duration) -> Timestamp {
    now.checked_add(span).unwrap_or(now)
}

// ---- The authorization request ------------------------------------------------------------------------

/// The parameters of an authorization request (RFC 6749 section 4.1.1, RFC 7636, RFC 8707), as received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorizeRequest {
    /// `client_id`.
    pub client_id: String,
    /// `redirect_uri`: optional only when the application registered exactly one.
    pub redirect_uri: Option<String>,
    /// `response_type`: must be `code`.
    pub response_type: Option<String>,
    /// `scope`: space-separated scope names; required of public clients.
    pub scope: Option<String>,
    /// `state`, passed back unchanged.
    pub state: Option<String>,
    /// `code_challenge`; required of public clients (PKCE).
    pub code_challenge: Option<String>,
    /// `code_challenge_method`: must be `S256`.
    pub code_challenge_method: Option<String>,
    /// `resource`: this instance or its MCP endpoint.
    pub resource: Option<String>,
    /// `nonce` (OpenID Connect): put into the ID token unchanged.
    pub nonce: Option<String>,
    /// When the user signed in (the `auth_time` of the ID token); the interface passes the session's
    /// start. `None`: the time of the request.
    pub auth_time: Option<Timestamp>,
    /// `repository` (repeatable), `owner/name`: restrict the grant to these repositories.
    pub repositories: Vec<String>,
}

/// Why an authorization request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorizeFailure {
    /// The client or the redirect URI is unknown or does not fit: tell the user on a page and never
    /// redirect (RFC 6749 section 4.1.2.1).
    Invalid(OAuthError),
    /// Redirect to the registered redirect URI with the error and `state`.
    Redirect {
        /// The registered redirect URI.
        redirect_uri: String,
        /// The error.
        error: OAuthError,
        /// The client's `state`, when it was acceptable.
        state: Option<String>,
    },
}

impl From<Error> for AuthorizeFailure {
    fn from(error: Error) -> Self {
        Self::Invalid(error.into())
    }
}

impl From<cove_store::StoreError> for AuthorizeFailure {
    fn from(error: cove_store::StoreError) -> Self {
        Self::Invalid(error.into())
    }
}

/// The canonical form of the `resource` of a request (RFC 8707): this instance or its MCP endpoint.
/// `Ok(None)` when the request names none; `invalid_target` for any other resource.
fn canonical(ctx: &Ctx, resource: Option<&str>) -> Result<Option<String>, OAuthError> {
    resource
        .map(|resource| {
            super::resource::canonical_resource(&ctx.base_url(), resource).ok_or(OAuthError::new(
                "invalid_target",
                "the resource is not this server",
            ))
        })
        .transpose()
}

/// The scope of a confidential client's request that names none: what a CI server needs to read the
/// user, their organizations and repositories, and to create hooks and report statuses.
const CONFIDENTIAL_DEFAULT_SCOPE: &str = "read:user read:organization write:repository";

/// Checks an authorization request of the signed-in user and stores it until the user decides. Returns the
/// id of the pending request, for the consent page.
///
/// The actor must be a user in a browser session ([`Actor::User`]).
pub async fn begin_authorization(
    ctx: &Ctx,
    actor: &Actor,
    request: AuthorizeRequest,
) -> Result<String, AuthorizeFailure> {
    let Actor::User(user) = actor else {
        return Err(AuthorizeFailure::Invalid(OAuthError::new(
            "access_denied",
            "sign in first",
        )));
    };
    let Some(client) = super::clients::resolve_client(ctx, &request.client_id)
        .await
        .map_err(AuthorizeFailure::Invalid)?
    else {
        return Err(AuthorizeFailure::Invalid(OAuthError::invalid_client(
            "unknown client_id",
        )));
    };
    let application = client.application.id;
    let registered = store::redirect_uris(ctx.store().reader(), application).await?;
    let (redirect_uri, redirect_given) = match request.redirect_uri.as_deref() {
        Some(given) => {
            if !registered.iter().any(|uri| rules::redirect_matches(uri, given)) {
                return Err(AuthorizeFailure::Invalid(OAuthError::invalid_request(
                    "the redirect_uri is not registered for this client",
                )));
            }
            (given.to_owned(), true)
        }
        None => match registered.as_slice() {
            [only] => (only.clone(), false),
            _ => {
                return Err(AuthorizeFailure::Invalid(OAuthError::invalid_request(
                    "redirect_uri is required",
                )));
            }
        },
    };

    // From here on the redirect URI is trusted: errors go to it.
    let state = request.state.clone().filter(|state| state.len() <= STATE_MAX_LEN);
    let fail = |error: OAuthError| AuthorizeFailure::Redirect {
        redirect_uri: redirect_uri.clone(),
        error,
        state: state.clone(),
    };
    if request
        .state
        .as_ref()
        .is_some_and(|state| state.len() > STATE_MAX_LEN)
    {
        return Err(fail(OAuthError::invalid_request("state is too long")));
    }
    if request.response_type.as_deref() != Some("code") {
        return Err(fail(OAuthError::new(
            "unsupported_response_type",
            "only the authorization code flow (response_type=code) is supported",
        )));
    }
    // A confidential client authenticates itself at the token endpoint, so RFC 9700 lets it leave PKCE
    // out, and plain OAuth 2.0 clients (Woodpecker, Drone, Jenkins plugins) send neither a challenge nor a
    // scope. Public clients need PKCE and a scope as before.
    let confidential = client.secret_hash.is_some();
    let challenge = match request.code_challenge.as_deref() {
        Some(challenge) => {
            if request.code_challenge_method.as_deref() != Some("S256") {
                return Err(fail(OAuthError::invalid_request(
                    "code_challenge_method must be S256",
                )));
            }
            if !rules::valid_challenge(challenge) {
                return Err(fail(OAuthError::invalid_request(
                    "code_challenge is not a base64url SHA-256",
                )));
            }
            challenge
        }
        None if confidential => "",
        None => {
            return Err(fail(OAuthError::invalid_request(
                "code_challenge is required (PKCE)",
            )));
        }
    };
    let scope = match request.scope.as_deref() {
        Some(scope) => scope,
        None if confidential => CONFIDENTIAL_DEFAULT_SCOPE,
        None => return Err(fail(OAuthError::invalid_scope("scope is required"))),
    };
    let Ok((scopes, identity)) = rules::parse_scope_request(scope) else {
        return Err(fail(OAuthError::invalid_scope(
            "the scope is empty or names an unknown scope",
        )));
    };
    if request
        .nonce
        .as_deref()
        .is_some_and(|nonce| !oidc::valid_nonce(nonce))
    {
        return Err(fail(OAuthError::invalid_request(
            "the nonce is empty, too long or malformed",
        )));
    }
    if rules::has_admin(scopes) && !user.is_admin() {
        return Err(fail(OAuthError::invalid_scope(
            "the administration scopes may be granted by administrators only",
        )));
    }
    let resource = match canonical(ctx, request.resource.as_deref()) {
        Ok(resource) => resource,
        Err(error) => return Err(fail(error)),
    };
    let repositories = if request.repositories.is_empty() {
        None
    } else {
        if request.repositories.len() > GRANT_REPOSITORIES_MAX {
            return Err(fail(OAuthError::invalid_request("too many repositories")));
        }
        let mut ids: Vec<RepoId> = Vec::new();
        for name in &request.repositories {
            let Some((owner, repo)) = name.split_once('/') else {
                return Err(fail(OAuthError::invalid_request("repository must be owner/name")));
            };
            match repos::get_repository(ctx, actor, RepoRef::name(owner, repo)).await {
                Ok(found) => ids.push(found.id),
                Err(Error::NotFound) => {
                    return Err(fail(OAuthError::invalid_request("unknown repository")));
                }
                Err(error) => return Err(AuthorizeFailure::Invalid(error.into())),
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Some(ids)
    };

    let id = secret::new_request_id()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::delete_expired_flow_rows(uow.tx(), now, after_back(now, CODE_KEEP)).await?;
    store::touch_used(uow.tx(), application, now, super::clients::TOUCH_GAP_MILLIS).await?;
    store::insert_request(
        uow.tx(),
        &NewRequest {
            request_hash: &hash_secret(&id),
            user_id: user.id(),
            application_id: application,
            redirect_uri: &redirect_uri,
            redirect_given,
            state: state.as_deref(),
            code_challenge: challenge,
            scopes: &scopes.to_string(),
            repositories: repositories.as_deref().map(join_ids).as_deref(),
            identity_scopes: &identity.to_string(),
            nonce: request.nonce.as_deref(),
            auth_time: Some(request.auth_time.unwrap_or(now)),
            resource: resource.as_deref(),
            now,
            expires_at: after(now, REQUEST_LIFETIME),
        },
    )
    .await?;
    uow.commit().await?;
    Ok(id)
}

/// A moment `span` before `now`.
fn after_back(now: Timestamp, span: Duration) -> Timestamp {
    Timestamp::from_unix_millis(
        now.as_unix_millis()
            .saturating_sub(i64::try_from(span.as_millis()).unwrap_or(i64::MAX)),
    )
}

fn join_ids(ids: &[RepoId]) -> String {
    ids.iter()
        .map(|id| id.get().to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn split_ids(text: Option<&str>) -> Option<Vec<RepoId>> {
    text.map(|text| {
        text.split(',')
            .filter_map(|part| part.parse::<i64>().ok())
            .map(RepoId::new)
            .collect()
    })
}

// ---- Consent --------------------------------------------------------------------------------------------

/// What the consent page shows about a pending request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingAuthorization {
    /// The application's name (user content).
    pub application_name: String,
    /// Where the browser goes after the decision: the host (with port) of the redirect URI, or the scheme
    /// of an app's URI.
    pub redirect_host: String,
    /// The scopes asked for.
    pub scopes: Scopes,
    /// The OpenID Connect scopes asked for.
    pub identity_scopes: IdentityScopes,
    /// The repositories the grant would be restricted to (`owner/name`); `None` when not restricted.
    pub repositories: Option<Vec<String>>,
}

async fn load_request(ctx: &Ctx, actor: &Actor, id: &str) -> Result<store::RequestRow, Error> {
    let Actor::User(user) = actor else {
        return Err(Error::Unauthenticated);
    };
    if !secret::well_formed_request_id(id) {
        return Err(Error::NotFound);
    }
    let row = store::find_request(ctx.store().reader(), &hash_secret(id))
        .await?
        .ok_or(Error::NotFound)?;
    // Someone else's request, or one that ran out, does not exist.
    if row.user_id != user.id() || row.expires_at <= ctx.now() {
        return Err(Error::NotFound);
    }
    Ok(row)
}

/// The pending authorization request `id` of the signed-in user, for the consent page.
///
/// Errors: `Unauthenticated`, `NotFound` (unknown, expired, decided, someone else's).
pub async fn pending_authorization(
    ctx: &Ctx,
    actor: &Actor,
    id: &str,
) -> Result<PendingAuthorization, Error> {
    let row = load_request(ctx, actor, id).await?;
    let application = store::get_application(ctx.store().reader(), row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    let repositories = match split_ids(row.repositories.as_deref()) {
        None => None,
        Some(ids) => {
            let mut names = Vec::with_capacity(ids.len());
            for repo in ids {
                // A repository that vanished or is not readable any more: the request is stale.
                let found = repos::get_repository(ctx, actor, RepoRef::Id(repo)).await?;
                names.push(found.full_name);
            }
            Some(names)
        }
    };
    Ok(PendingAuthorization {
        application_name: application.name,
        redirect_host: rules::redirect_label(&row.redirect_uri),
        scopes: Scopes::parse(&row.scopes).map_err(|_| Error::Internal)?,
        identity_scopes: IdentityScopes::parse_stored(&row.identity_scopes),
        repositories,
    })
}

/// What the browser is sent to after a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Decision {
    /// The registered redirect URI.
    pub redirect_uri: String,
    /// The client's `state`.
    pub state: Option<String>,
    /// The outcome.
    pub outcome: DecisionOutcome,
}

/// The outcome of a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionOutcome {
    /// The user approved: the code to put into the redirect.
    Approved(AuthorizationCode),
    /// The user denied: `access_denied`.
    Denied,
}

/// Records the user's decision on a pending request. The request is used up either way. Approving issues
/// an authorization code, valid [`CODE_LIFETIME`], bound to the client, the redirect URI and the PKCE
/// challenge of the request.
///
/// Errors: `Unauthenticated`, `NotFound` (unknown, expired, decided, someone else's, or the repositories
/// or the application are gone), `Forbidden` (the account is disabled).
pub async fn decide_authorization(
    ctx: &Ctx,
    actor: &Actor,
    id: &str,
    approved: bool,
) -> Result<Decision, Error> {
    let row = load_request(ctx, actor, id).await?;
    let Actor::User(user) = actor else {
        return Err(Error::Unauthenticated);
    };
    let mut uow = ctx.write(actor).await?;
    // Used up, whatever follows.
    if !store::delete_request(uow.tx(), row.id).await? {
        return Err(Error::NotFound);
    }
    let now = uow.now();
    if !approved {
        uow.commit().await?;
        return Ok(Decision {
            redirect_uri: row.redirect_uri,
            state: row.state,
            outcome: DecisionOutcome::Denied,
        });
    }
    let current = user_store::get(uow.tx(), user.id())
        .await?
        .ok_or(Error::NotFound)?;
    if current.state != "active" {
        return Err(Error::Forbidden);
    }
    if store::get_application(uow.tx(), row.application_id)
        .await?
        .is_none()
    {
        return Err(Error::NotFound);
    }
    if let Some(ids) = split_ids(row.repositories.as_deref()) {
        repos::check_readable_by(
            &mut uow,
            UserActor::new(user.id(), current.is_admin),
            &ids,
            ctx.instance().require_sign_in,
        )
        .await?;
    }
    let code = AuthorizationCode::generate()?;
    store::insert_code(
        uow.tx(),
        &NewCode {
            code_hash: &hash_secret(code.expose()),
            user_id: user.id(),
            application_id: row.application_id,
            redirect_uri: &row.redirect_uri,
            redirect_given: row.redirect_given,
            code_challenge: &row.code_challenge,
            scopes: &row.scopes,
            repositories: row.repositories.as_deref(),
            identity_scopes: &row.identity_scopes,
            nonce: row.nonce.as_deref(),
            auth_time: row.auth_time,
            resource: row.resource.as_deref(),
            now,
            expires_at: after(now, CODE_LIFETIME),
        },
    )
    .await?;
    uow.commit().await?;
    Ok(Decision {
        redirect_uri: row.redirect_uri,
        state: row.state,
        outcome: DecisionOutcome::Approved(code),
    })
}

// ---- Client authentication ------------------------------------------------------------------------------

/// The client credentials of a request to the token or revocation endpoint.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClientCredentials {
    /// The client id (from the `Authorization: Basic` header or the body).
    pub client_id: Option<String>,
    /// The client secret, when the client authenticates.
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for ClientCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCredentials")
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .finish()
    }
}

/// Authenticates the client: a confidential one with its secret, a public one by its id alone (and without
/// a secret).
async fn authenticate_client(
    ctx: &Ctx,
    credentials: &ClientCredentials,
) -> Result<ApplicationAuth, OAuthError> {
    let Some(client_id) = credentials.client_id.as_deref() else {
        return Err(OAuthError::invalid_client("client authentication is required"));
    };
    let denied = OAuthError::invalid_client("client authentication failed");
    let Some(app) = store::find_application(ctx.store().reader(), client_id).await? else {
        return Err(denied);
    };
    match (&app.secret_hash, credentials.client_secret.as_deref()) {
        (Some(hash), Some(presented)) => {
            let presented = hash_secret(presented);
            if bool::from(hash.as_bytes().ct_eq(presented.as_bytes())) {
                Ok(app)
            } else {
                Err(denied)
            }
        }
        (Some(_), None) | (None, Some(_)) => Err(denied),
        (None, None) => Ok(app),
    }
}

// ---- The token endpoint -----------------------------------------------------------------------------------

/// A request to the token endpoint (RFC 6749 section 4.1.3 and 6), as received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenRequest {
    /// The client's credentials.
    pub client: ClientCredentials,
    /// `grant_type`: `authorization_code` or `refresh_token`.
    pub grant_type: String,
    /// `code` (authorization code grant).
    pub code: Option<String>,
    /// `redirect_uri` (authorization code grant): required when the authorization request named one.
    pub redirect_uri: Option<String>,
    /// `code_verifier` (authorization code grant), required.
    pub code_verifier: Option<String>,
    /// `refresh_token` (refresh token grant).
    pub refresh_token: Option<String>,
    /// `scope` (refresh token grant): a subset of the grant's scopes.
    pub scope: Option<String>,
    /// `resource`: this instance or its MCP endpoint.
    pub resource: Option<String>,
}

/// What the token endpoint hands out.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct IssuedTokens {
    /// The access token.
    pub access_token: TokenSecret,
    /// Seconds until it expires.
    pub expires_in: u64,
    /// The new refresh token (the one presented, if any, is used up).
    pub refresh_token: RefreshSecret,
    /// The scopes of the access token.
    pub scopes: Scopes,
    /// The OpenID Connect scopes of the grant.
    pub identity_scopes: IdentityScopes,
    /// The ID token, when the grant includes `openid`.
    pub id_token: Option<IdToken>,
}

impl IssuedTokens {
    /// The scopes as the `scope` field of the response (space-separated).
    pub fn scope(&self) -> String {
        rules::scope_parameter(self.scopes, self.identity_scopes)
    }
}

/// Commits what was changed so far (the deletion of a burnt code or a revoked grant) and answers `error`.
async fn commit_and_fail(uow: UnitOfWork, error: OAuthError) -> OAuthError {
    match uow.commit().await {
        Ok(()) => error,
        Err(store_error) => store_error.into(),
    }
}

/// Deletes a code that failed a check (it can never be used again), commits and answers `error`.
async fn burn(mut uow: UnitOfWork, code: i64, error: OAuthError) -> OAuthError {
    if let Err(store_error) = store::delete_code(uow.tx(), code).await {
        return store_error.into();
    }
    commit_and_fail(uow, error).await
}

/// The token endpoint: exchanges an authorization code or a refresh token for an access token and a new
/// refresh token.
///
/// Errors are the OAuth ones of RFC 6749 section 5.2; see the module documentation for which failures burn
/// the code or revoke the grant.
pub async fn issue_tokens(ctx: &Ctx, request: TokenRequest) -> Result<IssuedTokens, OAuthError> {
    let client = authenticate_client(ctx, &request.client).await?;
    let resource = canonical(ctx, request.resource.as_deref())?;
    match request.grant_type.as_str() {
        "authorization_code" => exchange_code(ctx, &client, request, resource).await,
        "refresh_token" => refresh(ctx, &client, request, resource).await,
        _ => Err(OAuthError::new(
            "unsupported_grant_type",
            "grant_type must be authorization_code or refresh_token",
        )),
    }
}

async fn exchange_code(
    ctx: &Ctx,
    client: &ApplicationAuth,
    request: TokenRequest,
    resource: Option<String>,
) -> Result<IssuedTokens, OAuthError> {
    let Some(code) = request.code.as_deref() else {
        return Err(OAuthError::invalid_request("code is required"));
    };
    let verifier = request.code_verifier.as_deref();
    if let Some(verifier) = verifier
        && !rules::valid_verifier(verifier)
    {
        return Err(OAuthError::invalid_request("code_verifier is malformed"));
    }
    let invalid = OAuthError::invalid_grant("the code is invalid, expired or was used");
    if !AuthorizationCode::well_formed(code) {
        return Err(invalid);
    }
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let Some(row) = store::find_code(uow.tx(), &hash_secret(code)).await? else {
        return Err(invalid);
    };
    // A second use: the code leaked, so what it made is revoked.
    if row.used_at.is_some() {
        if let Some(grant) = row.grant_id {
            store::delete_grant(uow.tx(), grant).await?;
            tracing::warn!(application = %row.application_id, "an authorization code was used twice: the grant is revoked");
        }
        return Err(commit_and_fail(uow, invalid).await);
    }
    // Every other failure burns the code.
    if row.application_id != client.application.id {
        return Err(burn(uow, row.id, invalid).await);
    }
    if row.expires_at <= now {
        return Err(burn(uow, row.id, invalid).await);
    }
    let redirect_ok = match (&request.redirect_uri, row.redirect_given) {
        (Some(presented), _) => presented == &row.redirect_uri,
        (None, given) => !given,
    };
    if !redirect_ok {
        return Err(burn(
            uow,
            row.id,
            OAuthError::invalid_grant("the redirect_uri does not match the authorization request"),
        )
        .await);
    }
    // A code without a challenge was issued to a confidential client (see `begin_authorization`); one with a
    // challenge needs its verifier.
    if verifier.is_none() && !row.code_challenge.is_empty() {
        return Err(burn(
            uow,
            row.id,
            OAuthError::invalid_request("code_verifier is required (PKCE)"),
        )
        .await);
    }
    let pkce_ok = match verifier {
        Some(verifier) => rules::verifier_matches(verifier, &row.code_challenge),
        None => client.secret_hash.is_some(),
    };
    if !pkce_ok {
        return Err(burn(
            uow,
            row.id,
            OAuthError::invalid_grant("the code_verifier does not match the code_challenge"),
        )
        .await);
    }
    // The token is bound to the resource of the authorization request; a token request may name it again
    // (or name one when the request did not), but never another (RFC 8707 section 2.2).
    let audience = match (&resource, &row.resource) {
        (Some(asked), Some(authorized)) if asked != authorized => {
            return Err(burn(
                uow,
                row.id,
                OAuthError::new(
                    "invalid_target",
                    "the resource differs from the one of the authorization request",
                ),
            )
            .await);
        }
        (asked, authorized) => asked.clone().or_else(|| authorized.clone()),
    };
    let user = user_store::get(uow.tx(), row.user_id).await?;
    let Some(user) = user.filter(|user| user.state == "active") else {
        return Err(burn(uow, row.id, invalid).await);
    };
    let repositories = split_ids(row.repositories.as_deref());
    if let Some(ids) = &repositories
        && repos::check_readable_by(
            &mut uow,
            UserActor::new(user.id, user.is_admin),
            ids,
            ctx.instance().require_sign_in,
        )
        .await
        .is_err()
    {
        return Err(burn(uow, row.id, invalid).await);
    }
    let scopes = Scopes::parse(&row.scopes).map_err(|_| OAuthError::server_error())?;

    let grant = store::insert_grant(
        uow.tx(),
        &NewGrant {
            user_id: user.id,
            application_id: row.application_id,
            scopes: &scopes.to_string(),
            restricted: repositories.is_some(),
            identity_scopes: &row.identity_scopes,
            auth_time: row.auth_time,
            audience: audience.as_deref(),
            now,
        },
    )
    .await?;
    if let Some(ids) = &repositories {
        store::insert_grant_repositories(uow.tx(), grant, ids).await?;
    }
    store::mark_code_used(uow.tx(), row.id, grant, now).await?;
    store::touch_used(
        uow.tx(),
        client.application.id,
        now,
        super::clients::TOUCH_GAP_MILLIS,
    )
    .await?;
    let identity = IdentityScopes::parse_stored(&row.identity_scopes);
    let mut issued = issue_for_grant(
        &mut uow,
        grant,
        user.id,
        scopes,
        identity,
        repositories,
        audience.as_deref(),
        now,
    )
    .await?;
    uow.commit().await?;
    add_id_token(
        ctx,
        &mut issued,
        user.id,
        &client.application.client_id,
        row.nonce.as_deref(),
        row.auth_time,
    )
    .await?;
    Ok(issued)
}

/// Adds the ID token to the response when the grant includes `openid`. The key is made on first use, so
/// this runs after the transaction that issued the tokens.
async fn add_id_token(
    ctx: &Ctx,
    issued: &mut IssuedTokens,
    user: UserId,
    client_id: &str,
    nonce: Option<&str>,
    auth_time: Option<Timestamp>,
) -> Result<(), OAuthError> {
    if !issued.identity_scopes.openid {
        return Ok(());
    }
    let token = oidc::issue_id_token(
        ctx,
        IdTokenInput {
            user,
            client_id,
            scopes: issued.identity_scopes,
            nonce,
            auth_time,
            access_token: issued.access_token.expose(),
        },
    )
    .await?;
    issued.id_token = Some(token);
    Ok(())
}

/// Makes the access token and the refresh token of a grant inside a transaction.
#[allow(clippy::too_many_arguments)] // the pieces of one grant's tokens; a struct would only rename them
async fn issue_for_grant(
    uow: &mut UnitOfWork,
    grant: GrantId,
    user: UserId,
    scopes: Scopes,
    identity_scopes: IdentityScopes,
    repositories: Option<Vec<RepoId>>,
    audience: Option<&str>,
    now: Timestamp,
) -> Result<IssuedTokens, OAuthError> {
    let created = tokens::insert_token(
        uow,
        NewTokenInput {
            owner: user,
            name: "",
            scopes,
            read_only: false,
            expires_at: Some(after(now, ACCESS_TOKEN_LIFETIME)),
            repositories,
            oauth_grant: Some(grant),
            audience,
        },
    )
    .await?;
    let refresh = RefreshSecret::generate()?;
    store::insert_refresh(
        uow.tx(),
        grant,
        &hash_secret(refresh.expose()),
        now,
        after(now, REFRESH_TOKEN_LIFETIME),
    )
    .await?;
    Ok(IssuedTokens {
        access_token: created.secret,
        expires_in: ACCESS_TOKEN_LIFETIME.as_secs(),
        refresh_token: refresh,
        scopes,
        identity_scopes,
        id_token: None,
    })
}

async fn refresh(
    ctx: &Ctx,
    client: &ApplicationAuth,
    request: TokenRequest,
    resource: Option<String>,
) -> Result<IssuedTokens, OAuthError> {
    let Some(presented) = request.refresh_token.as_deref() else {
        return Err(OAuthError::invalid_request("refresh_token is required"));
    };
    let invalid = OAuthError::invalid_grant("the refresh token is invalid, expired or was used");
    if !RefreshSecret::well_formed(presented) {
        return Err(invalid);
    }
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let Some(row) = store::find_refresh(uow.tx(), &hash_secret(presented)).await? else {
        return Err(invalid);
    };
    if row.application_id != client.application.id {
        return Err(invalid);
    }
    // A rotated token again: it leaked (the thief or the client holds a newer one). Revoke everything.
    if row.rotated_at.is_some() {
        store::delete_grant(uow.tx(), row.grant_id).await?;
        tracing::warn!(application = %row.application_id, "a rotated refresh token was used again: the grant is revoked");
        return Err(commit_and_fail(uow, invalid).await);
    }
    if row.expires_at <= now {
        return Err(invalid);
    }
    let Some(grant) = store::get_grant(uow.tx(), row.grant_id).await? else {
        return Err(invalid);
    };
    // A refresh keeps the grant's audience: it cannot be moved to another resource.
    if let (Some(asked), Some(bound)) = (&resource, &grant.audience)
        && asked != bound
    {
        return Err(OAuthError::new(
            "invalid_target",
            "the resource differs from the one the grant was made for",
        ));
    }
    let user = user_store::get(uow.tx(), grant.user_id).await?;
    let Some(user) = user.filter(|user| user.state == "active") else {
        return Err(invalid);
    };
    let granted = Scopes::parse(&grant.scopes).map_err(|_| OAuthError::server_error())?;
    // The identity scopes belong to the grant; a refresh may not narrow them (the userinfo endpoint
    // answers by the grant), only name some of them.
    let identity = IdentityScopes::parse_stored(&grant.identity_scopes);
    let scopes = match request.scope.as_deref() {
        None => granted,
        Some(text) => {
            let Ok((wanted, wanted_identity)) = rules::parse_scope_request(text) else {
                return Err(OAuthError::invalid_scope(
                    "the scope is empty or names an unknown scope",
                ));
            };
            if !granted.contains(wanted) || !identity.contains(wanted_identity) {
                return Err(OAuthError::invalid_scope("the scope is wider than the grant"));
            }
            wanted
        }
    };
    let repositories = if grant.restricted {
        Some(store::grant_repositories(uow.tx(), grant.id).await?)
    } else {
        None
    };
    store::mark_refresh_rotated(uow.tx(), row.id, now).await?;
    store::delete_expired_grant_tokens(uow.tx(), grant.id, now).await?;
    store::touch_used(
        uow.tx(),
        client.application.id,
        now,
        super::clients::TOUCH_GAP_MILLIS,
    )
    .await?;
    let mut issued = issue_for_grant(
        &mut uow,
        grant.id,
        user.id,
        scopes,
        identity,
        repositories,
        grant.audience.as_deref(),
        now,
    )
    .await?;
    uow.commit().await?;
    let auth_time = grant.auth_time;
    add_id_token(
        ctx,
        &mut issued,
        user.id,
        &client.application.client_id,
        None,
        auth_time,
    )
    .await?;
    Ok(issued)
}

// ---- Revocation (RFC 7009) ----------------------------------------------------------------------------------

/// Revokes a token the client was issued: revoking an access token or a refresh token ends the whole grant
/// (both kinds stop working). A token that is unknown, already gone or belongs to another client is not an
/// error and changes nothing (RFC 7009 section 2.2), so the answer reveals nothing.
///
/// Errors: `invalid_client` when the client does not authenticate.
pub async fn revoke(ctx: &Ctx, client: ClientCredentials, token: &str) -> Result<(), OAuthError> {
    let client = authenticate_client(ctx, &client).await?;
    let application: ApplicationId = client.application.id;
    let mut uow = ctx.write(&Actor::System).await?;
    let grant = if RefreshSecret::well_formed(token) {
        store::find_refresh(uow.tx(), &hash_secret(token))
            .await?
            .filter(|row| row.application_id == application)
            .map(|row| row.grant_id)
    } else {
        match tokens::find_by_value(ctx, token).await? {
            Some(row) => store::grant_of_token(uow.tx(), row.id)
                .await?
                .filter(|(_, app)| *app == application)
                .map(|(grant, _)| grant),
            None => None,
        }
    };
    if let Some(grant) = grant {
        store::delete_grant(uow.tx(), grant).await?;
    }
    uow.commit().await?;
    Ok(())
}
