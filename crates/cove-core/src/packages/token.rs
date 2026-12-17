//! The bearer tokens of the container registry (E23.2): Docker's token authentication.
//!
//! `GET /v2/` answers `401` with `WWW-Authenticate: Bearer realm=".../v2/token"`; the client then calls the
//! token endpoint with its credentials (Basic: user name and password or access token; none: anonymous)
//! and sends the returned token as `Authorization: Bearer` to the registry. [`issue_registry_token`] makes
//! the token, [`authenticate_registry`] resolves what a request presents. A registry token stands for the
//! credentials it was made from (the user, or the access token with its scopes and restrictions) and
//! lives [`TOKEN_TTL`]; only its SHA-256 is stored. Access tokens and passwords are accepted directly at
//! the registry as well, as they are for git over HTTP.

use std::net::IpAddr;
use std::time::Duration;

use cove_store::ids::UserId;
use cove_store::packages as store;
use serde::Serialize;

use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::git_auth::{self, GitCredentials};

/// How long a registry token works.
pub const TOKEN_TTL: Duration = Duration::from_secs(3600);

/// The start of a registry token's value; tells it from an access token.
const PREFIX: &str = "cvr_";

/// A registry token as the token endpoint returns it.
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct RegistryToken {
    /// The value.
    pub token: String,
    /// Seconds it works.
    pub expires_in: u64,
}

/// Checks the credentials and makes a registry token for them: anonymous for none.
///
/// Errors: `Unauthenticated` for wrong credentials, `RateLimited`.
pub async fn issue_registry_token(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
) -> Result<RegistryToken, Error> {
    let actor = authenticate_registry(ctx, credentials, client).await?;
    let (user, access_token) = match &actor {
        Actor::Anonymous => (None, None),
        Actor::User(user) => (Some(user.id()), None),
        Actor::Token(token) => (Some(token.user()), Some(token.token())),
        Actor::System | Actor::DeployKey(_) => return Err(Error::Forbidden),
    };
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Internal)?;
    let value = format!(
        "{PREFIX}{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let hash = crate::tokens::hash_secret(&value);
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let expires = now.checked_add(TOKEN_TTL).ok_or(Error::Internal)?;
    store::insert_registry_token(uow.tx(), &hash, user, access_token, now, expires).await?;
    uow.commit().await?;
    Ok(RegistryToken {
        token: value,
        expires_in: TOKEN_TTL.as_secs(),
    })
}

/// Resolves what a registry request presents: a registry token, or the credentials git over HTTP accepts.
///
/// Errors: `Unauthenticated`, `RateLimited`.
pub async fn authenticate_registry(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
) -> Result<Actor, Error> {
    if let GitCredentials::Bearer(value) = credentials
        && value.expose().starts_with(PREFIX)
    {
        return by_registry_token(ctx, value.expose()).await;
    }
    git_auth::authenticate_for(ctx, "registry", credentials, client).await
}

async fn by_registry_token(ctx: &Ctx, value: &str) -> Result<Actor, Error> {
    let hash = crate::tokens::hash_secret(value);
    let row = store::find_registry_token(ctx.store().reader(), &hash)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if row.expires_at <= ctx.now() {
        return Err(Error::Unauthenticated);
    }
    if let Some(token) = row.access_token_id {
        return crate::tokens::actor_for_token_id(ctx, token).await;
    }
    match row.user_id {
        None => Ok(Actor::Anonymous),
        Some(user) => user_actor(ctx, user).await,
    }
}

async fn user_actor(ctx: &Ctx, user: UserId) -> Result<Actor, Error> {
    let found = cove_store::users::get(ctx.store().reader(), user)
        .await?
        .filter(|u| u.state == "active")
        .ok_or(Error::Unauthenticated)?;
    Ok(Actor::User(UserActor::new(found.id, found.is_admin)))
}
