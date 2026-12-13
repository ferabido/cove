//! Grants: what a user consented to for an application. List, look up and revoke them (E03.17).

use crate::security_log::{NewEntry, kinds};
use cove_store::Timestamp;
use cove_store::ids::{ApplicationId, GrantId, RepoId, UserId};
use cove_store::oauth::{self as store, GrantRow, ListGrants};
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::policy;
use crate::actor::{Access, Actor, Scopes};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::users::UserRef;

const GRANTS_LIST: &str = "oauth_grants";

/// The application of a grant, as far as a grant list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct GrantApplication {
    /// The id.
    pub id: ApplicationId,
    /// The name (user content).
    pub name: String,
    /// The public client id.
    pub client_id: String,
}

/// A grant as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct GrantInfo {
    /// The id.
    pub id: GrantId,
    /// The user who consented.
    pub user: UserId,
    /// The application.
    pub application: GrantApplication,
    /// The scopes the application has through this grant.
    pub scopes: Scopes,
    /// The repositories the grant is restricted to; `None` when it is not restricted.
    pub repositories: Option<Vec<RepoId>>,
    /// When the user consented.
    pub created_at: Timestamp,
}

/// Filter of [`list_grants`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct GrantQuery {
    /// Whose grants: by default the acting user's. Administrators and `System` may name anyone.
    #[serde(default)]
    pub user: Option<UserRef>,
}

fn info(row: GrantRow, repositories: Option<Vec<RepoId>>) -> Result<GrantInfo, Error> {
    Ok(GrantInfo {
        scopes: Scopes::parse(&row.scopes).map_err(|error| {
            tracing::error!(grant = %row.id, %error, "unknown scope in the database");
            Error::Internal
        })?,
        id: row.id,
        user: row.user_id,
        application: GrantApplication {
            id: row.application_id,
            name: row.application_name,
            client_id: row.client_id,
        },
        repositories,
        created_at: row.created_at,
    })
}

/// Lists a user's grants, oldest first, one page at a time. Users list their own; administrators and
/// `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `cursor`, `user`
/// (`required` for `System` without one).
pub async fn list_grants(
    ctx: &Ctx,
    actor: &Actor,
    query: GrantQuery,
    page: PageRequest,
) -> Result<Page<GrantInfo>, Error> {
    let owner = match (&query.user, actor.user_id()) {
        (Some(UserRef::Id(id)), _) => {
            user_store::get(ctx.store().reader(), *id)
                .await?
                .ok_or(Error::NotFound)?
                .id
        }
        (Some(UserRef::Name(name)), _) => {
            user_store::get_by_lower_name(ctx.store().reader(), &name.to_lowercase())
                .await?
                .ok_or(Error::NotFound)?
                .id
        }
        (None, Some(id)) => id,
        (None, None) => {
            policy::acting_user(actor)?;
            return Err(Error::invalid("user", codes::REQUIRED));
        }
    };
    policy::grant_access(actor, owner, Access::Read)?;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(GRANTS_LIST))
        .transpose()?;
    let limit = page.limit();
    let mut read = ctx.store().read().await?;
    let rows = store::list_grants(
        &mut read,
        &ListGrants {
            user: owner,
            after: after.map(GrantId::new),
            limit: limit + 1,
        },
    )
    .await?;
    let shown: Vec<GrantId> = rows.iter().take(limit as usize).map(|row| row.id).collect();
    let repos = store::grant_repositories_of(&mut read, &shown).await?;
    drop(read);
    let items = rows
        .into_iter()
        .map(|row| {
            let list: Vec<RepoId> = repos
                .iter()
                .filter(|(grant, _)| *grant == row.id)
                .map(|(_, repo)| *repo)
                .collect();
            let restricted = row.restricted.then_some(list);
            Ok((row.id.get(), info(row, restricted)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(GRANTS_LIST, key),
        |(_, item)| item,
    ))
}

/// One grant. Visible to its user, administrators and `System`; anyone else learns `NotFound`.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without the scope), `NotFound`.
pub async fn get_grant(ctx: &Ctx, actor: &Actor, grant: GrantId) -> Result<GrantInfo, Error> {
    policy::acting_user(actor)?;
    let mut read = ctx.store().read().await?;
    let row = store::get_grant(&mut read, grant).await?.ok_or(Error::NotFound)?;
    policy::grant_access_existing(actor, row.user_id, Access::Read)?;
    let restricted = if row.restricted {
        Some(store::grant_repositories(&mut read, grant).await?)
    } else {
        None
    };
    drop(read);
    info(row, restricted)
}

/// Revokes a grant: every access token and refresh token issued under it stops working at once and the
/// application has to ask the user again. Users revoke their own grants; administrators and `System`
/// anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn revoke_grant(ctx: &Ctx, actor: &Actor, grant: GrantId) -> Result<(), Error> {
    policy::acting_user(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get_grant(uow.tx(), grant).await?.ok_or(Error::NotFound)?;
    policy::grant_access_existing(actor, row.user_id, Access::Write)?;
    store::delete_grant(uow.tx(), grant).await?;
    uow.audit(
        NewEntry::new(kinds::GRANT_REVOKED)
            .subject(row.user_id)
            .detail("grant_id", grant.get()),
    );
    uow.commit().await?;
    tracing::debug!(grant = %grant, user = %row.user_id, "OAuth grant revoked");
    Ok(())
}
