//! The first administrator of an instance (E04.3).
//!
//! A fresh instance has no user. Its first administrator is created together with an access token named
//! [`BOOTSTRAP_TOKEN_NAME`] with the scope `all`, in one transaction, so the person who set up the
//! instance can act at once (an MCP client, the REST API). The value is returned once.
//!
//! - [`bootstrap_admin`] is the bootstrap itself (`System` only: the environment bootstrap at start, later
//!   the setup page); it is refused with [`codes::ADMIN_EXISTS`] once an active administrator exists.
//! - [`create_admin`] creates an administrator: the bootstrap on an instance without one, otherwise one
//!   more administrator without a token (`ferabido-cove admin user create --admin`).
//! - [`admin_exists`] says whether the bootstrap is over (the start banner, the setup page).

use cove_store::users as store;
use serde::Serialize;

use super::{CreateUser, User, UserState, insert_user, policy, prepare_user, user_from_row};
use crate::actor::{Actor, Scope, Scopes};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::tokens::{CreatedToken, NewTokenInput, insert_token};

/// The name of the access token the bootstrap creates.
pub const BOOTSTRAP_TOKEN_NAME: &str = "bootstrap";

/// The result of [`bootstrap_admin`] and [`create_admin`]: the administrator and, when it was the first
/// one, the bootstrap token with its value, which is never available again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CreatedAdmin {
    /// The administrator.
    pub user: User,
    /// The bootstrap token: always from [`bootstrap_admin`], from [`create_admin`] only for the first
    /// administrator.
    pub token: Option<CreatedToken>,
}

/// Whether the instance has an active administrator, that is whether its bootstrap is over. Everyone may
/// ask.
///
/// Errors: none but `Internal`.
pub async fn admin_exists(ctx: &Ctx, actor: &Actor) -> Result<bool, Error> {
    let _ = actor;
    Ok(store::active_admin_exists(ctx.store().reader()).await?)
}

/// Bootstraps an instance: creates its first administrator (`input.is_admin` is ignored) and an access
/// token named [`BOOTSTRAP_TOKEN_NAME`] with the scope `all`, in one transaction. `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` as [`create_user`](super::create_user); `Conflict`
/// with [`codes::ADMIN_EXISTS`] once an active administrator exists, [`codes::NAME_TAKEN`] or
/// [`codes::EMAIL_TAKEN`]. Publishes [`Event::UserCreated`](crate::Event::UserCreated).
pub async fn bootstrap_admin(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<CreatedAdmin, Error> {
    policy::bootstrap(actor)?;
    create(ctx, actor, input, Mode::Bootstrap).await
}

/// Creates an administrator (`input.is_admin` is ignored). On an instance without an active
/// administrator this is the bootstrap: the same transaction creates the access token
/// [`BOOTSTRAP_TOKEN_NAME`] with the scope `all`, returned once. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` as [`create_user`](super::create_user); `Conflict`
/// with [`codes::NAME_TAKEN`] or [`codes::EMAIL_TAKEN`]. Publishes
/// [`Event::UserCreated`](crate::Event::UserCreated).
pub async fn create_admin(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<CreatedAdmin, Error> {
    policy::manage(actor)?;
    create(ctx, actor, input, Mode::FirstGetsToken).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Refuse when an administrator exists.
    Bootstrap,
    /// Create a token only when no administrator exists.
    FirstGetsToken,
}

async fn create(ctx: &Ctx, actor: &Actor, input: CreateUser, mode: Mode) -> Result<CreatedAdmin, Error> {
    let new = prepare_user(
        ctx,
        CreateUser {
            is_admin: true,
            ..input
        },
    )
    .await?;

    // The check and the inserts share the transaction: writers are serialized, so two bootstraps at once
    // cannot both find no administrator.
    let mut uow = ctx.write(actor).await?;
    let first = !store::active_admin_exists(uow.tx()).await?;
    if !first && mode == Mode::Bootstrap {
        return Err(Error::conflict(codes::ADMIN_EXISTS));
    }
    let row = insert_user(&mut uow, new, UserState::Active).await?;
    let token = if first {
        let scopes: Scopes = [Scope::All].into_iter().collect();
        let token = insert_token(
            &mut uow,
            NewTokenInput {
                owner: row.id,
                name: BOOTSTRAP_TOKEN_NAME,
                scopes,
                read_only: false,
                expires_at: None,
                repositories: None,
                oauth_grant: None,
                audience: None,
            },
        )
        .await?;
        Some(token)
    } else {
        None
    };
    uow.commit().await?;
    if let Some(token) = &token {
        tracing::info!(user = %row.id, token = %token.token.id, "first administrator created with the bootstrap token");
    }
    Ok(CreatedAdmin {
        user: user_from_row(row, actor)?,
        token,
    })
}
