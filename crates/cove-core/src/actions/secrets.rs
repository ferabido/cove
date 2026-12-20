//! Secrets and variables (E22.7) for the instance, an owner (a user or an organization) and a repository.
//!
//! | Function | Who may |
//! |---|---|
//! | [`set_secret`], [`delete_secret`], [`list_secrets`], [`set_variable`], [`delete_variable`], [`get_variable`], [`list_variables`] | the same people as for runners of that scope (see [`super::runners`]): administrators for the instance, the owner or an organization's owners, who may change the repository's settings |
//!
//! # Model
//!
//! A **secret** is sealed with the instance key (AES-256-GCM, [`crate::auth_sources`]'s sealing with its own
//! purpose) before it is stored and is never returned: lists and reads name it, say when it changed and
//! nothing else. A **variable** is plain text and can be read by those who may manage it.
//!
//! Names are case-insensitive and stored in upper case; they are letters, digits and `_`, do not start
//! with a digit and do not start with `GITHUB_` or `GITEA_` (Gitea's rules). A value is 1 to 64 KiB.
//!
//! **Precedence:** a job sees the entries of its repository, its owner and the instance; when the same name
//! exists at several scopes the narrowest wins (repository, then owner, then instance). A pull request
//! from another repository gets no secrets (only the job token), as in Gitea.
//!
//! **Masking:** [`mask`] replaces the value of every secret of a repository (and each of its lines) in log
//! text with `***` before a line is stored.

use std::collections::BTreeMap;

use cove_store::Timestamp;
use cove_store::actions::config::{self as store, ConfigRow, Kind};
use cove_store::ids::{RepoId, UserId};
use serde::Serialize;

use super::RunnerScope;
use crate::actor::{Access, Actor};
use crate::auth_sources::secrets as sealing;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};

const AAD: &[u8] = b"ferabido-cove actions secret v1";
const SECRETS_LIST: &str = "action_secrets";
const VARIABLES_LIST: &str = "action_variables";

/// The longest name.
pub const NAME_MAX: usize = 255;
/// The longest value, in bytes.
pub const VALUE_MAX: usize = 64 * 1024;
/// The longest description.
pub const DESCRIPTION_MAX: usize = 255;
/// The most entries of one kind in one scope.
pub const PER_SCOPE_MAX: i64 = 1000;
/// Log text shows a masked secret as this.
pub const MASK: &str = "***";

/// A secret without its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Secret {
    /// The name (upper case).
    pub name: String,
    /// A note.
    pub description: String,
    /// The scope it belongs to.
    pub scope: RunnerScope,
    /// Made.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

/// A variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Variable {
    /// The name (upper case).
    pub name: String,
    /// The value.
    pub value: String,
    /// A note.
    pub description: String,
    /// The scope it belongs to.
    pub scope: RunnerScope,
    /// Made.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
}

fn scope_of(row: &ConfigRow) -> Result<RunnerScope, Error> {
    row.scope().map(RunnerScope::from_store).ok_or(Error::Internal)
}

impl Secret {
    fn from_row(row: &ConfigRow) -> Result<Self, Error> {
        Ok(Self {
            name: row.name.clone(),
            description: row.description.clone(),
            scope: scope_of(row)?,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

impl Variable {
    fn from_row(row: &ConfigRow) -> Result<Self, Error> {
        Ok(Self {
            name: row.name.clone(),
            value: row.value.clone(),
            description: row.description.clone(),
            scope: scope_of(row)?,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The stored form of a name, or `Invalid` on `name`.
pub fn clean_name(name: &str) -> Result<String, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::invalid("name", codes::REQUIRED));
    }
    if name.len() > NAME_MAX {
        return Err(Error::invalid("name", codes::TOO_LONG));
    }
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !first_ok || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(Error::invalid("name", codes::INVALID));
    }
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("GITHUB_") || upper.starts_with("GITEA_") {
        return Err(Error::invalid("name", codes::RESERVED));
    }
    Ok(upper)
}

fn check_value(value: &str, description: &str) -> Result<(), Error> {
    if value.is_empty() {
        return Err(Error::invalid("value", codes::REQUIRED));
    }
    if value.len() > VALUE_MAX {
        return Err(Error::invalid("value", codes::TOO_LONG));
    }
    if description.chars().count() > DESCRIPTION_MAX {
        return Err(Error::invalid("description", codes::TOO_LONG));
    }
    Ok(())
}

async fn count(ctx: &Ctx, kind: Kind, scope: RunnerScope) -> Result<i64, Error> {
    let rows = store::list(
        ctx.store().reader(),
        kind,
        scope.to_store(),
        None,
        PER_SCOPE_MAX as u32 + 1,
    )
    .await?;
    Ok(rows.len() as i64)
}

async fn put(
    ctx: &Ctx,
    actor: &Actor,
    kind: Kind,
    scope: RunnerScope,
    name: &str,
    value: &str,
    description: &str,
) -> Result<ConfigRow, Error> {
    super::runners::authorize(ctx, actor, scope, Access::Write).await?;
    let name = clean_name(name)?;
    check_value(value, description)?;
    let stored = match kind {
        Kind::Secret => sealing::seal_for(&sealing::instance_key(ctx).await?, AAD, value)?,
        Kind::Variable => value.to_owned(),
    };
    if store::get(ctx.store().reader(), kind, scope.to_store(), &name)
        .await?
        .is_none()
        && count(ctx, kind, scope).await? >= PER_SCOPE_MAX
    {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = ctx.now();
    let mut tx = ctx.store().write().await?;
    store::upsert(&mut tx, kind, scope.to_store(), &name, &stored, description, now).await?;
    let row = store::get(&mut tx, kind, scope.to_store(), &name)
        .await?
        .ok_or(Error::Internal)?;
    tx.commit().await?;
    Ok(row)
}

async fn remove(ctx: &Ctx, actor: &Actor, kind: Kind, scope: RunnerScope, name: &str) -> Result<(), Error> {
    super::runners::authorize(ctx, actor, scope, Access::Write).await?;
    let name = clean_name(name)?;
    let mut tx = ctx.store().write().await?;
    let found = store::delete(&mut tx, kind, scope.to_store(), &name).await?;
    tx.commit().await?;
    if found { Ok(()) } else { Err(Error::NotFound) }
}

fn convert<T>(
    rows: Page<ConfigRow>,
    make: impl Fn(&ConfigRow) -> Result<T, Error>,
) -> Result<Page<T>, Error> {
    let items = rows.items.iter().map(make).collect::<Result<Vec<_>, _>>()?;
    Ok(Page {
        items,
        next_cursor: rows.next_cursor,
    })
}

async fn page_of(
    ctx: &Ctx,
    actor: &Actor,
    kind: Kind,
    scope: RunnerScope,
    page: PageRequest,
    purpose: &'static str,
) -> Result<Page<ConfigRow>, Error> {
    super::runners::authorize(ctx, actor, scope, Access::Read).await?;
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(purpose))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        kind,
        scope.to_store(),
        after.as_deref(),
        limit + 1,
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |last| Cursor::encode(purpose, &last.name),
        |item| item,
    ))
}

/// Makes a secret or replaces its value. The value is sealed; it is not returned.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (a scope the actor may not know); `Invalid` on `name`
/// (`required`, `too_long`, `invalid`, `reserved`) or `value` (`required`, `too_long`); `Conflict`
/// [`codes::LIMIT_REACHED`].
pub async fn set_secret(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    name: &str,
    value: &str,
    description: &str,
) -> Result<Secret, Error> {
    let row = put(ctx, actor, Kind::Secret, scope, name, value, description).await?;
    Secret::from_row(&row)
}

/// Deletes a secret.
///
/// Errors: as [`set_secret`]; `NotFound` when there is none.
pub async fn delete_secret(ctx: &Ctx, actor: &Actor, scope: RunnerScope, name: &str) -> Result<(), Error> {
    remove(ctx, actor, Kind::Secret, scope, name).await
}

/// The secrets of exactly this scope, by name (no values).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_secrets(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    page: PageRequest,
) -> Result<Page<Secret>, Error> {
    let rows = page_of(ctx, actor, Kind::Secret, scope, page, SECRETS_LIST).await?;
    convert(rows, Secret::from_row)
}

/// Makes a variable or replaces its value.
///
/// Errors: as [`set_secret`].
pub async fn set_variable(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    name: &str,
    value: &str,
    description: &str,
) -> Result<Variable, Error> {
    let row = put(ctx, actor, Kind::Variable, scope, name, value, description).await?;
    Variable::from_row(&row)
}

/// One variable of exactly this scope.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also when there is none).
pub async fn get_variable(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    name: &str,
) -> Result<Variable, Error> {
    super::runners::authorize(ctx, actor, scope, Access::Read).await?;
    let name = clean_name(name)?;
    let row = store::get(ctx.store().reader(), Kind::Variable, scope.to_store(), &name)
        .await?
        .ok_or(Error::NotFound)?;
    Variable::from_row(&row)
}

/// Deletes a variable.
///
/// Errors: as [`set_variable`]; `NotFound` when there is none.
pub async fn delete_variable(ctx: &Ctx, actor: &Actor, scope: RunnerScope, name: &str) -> Result<(), Error> {
    remove(ctx, actor, Kind::Variable, scope, name).await
}

/// The variables of exactly this scope, by name.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_variables(
    ctx: &Ctx,
    actor: &Actor,
    scope: RunnerScope,
    page: PageRequest,
) -> Result<Page<Variable>, Error> {
    let rows = page_of(ctx, actor, Kind::Variable, scope, page, VARIABLES_LIST).await?;
    convert(rows, Variable::from_row)
}

/// The variables a job of the repository sees (the narrowest scope wins).
pub(crate) async fn effective_variables(
    ctx: &Ctx,
    repository: RepoId,
    owner: UserId,
) -> Result<BTreeMap<String, String>, Error> {
    let rows = store::effective(ctx.store().reader(), Kind::Variable, repository, owner).await?;
    Ok(rows.into_iter().map(|r| (r.name, r.value)).collect())
}

/// The secrets a job of the repository sees, opened (the narrowest scope wins).
pub(crate) async fn effective_secrets(
    ctx: &Ctx,
    repository: RepoId,
    owner: UserId,
) -> Result<BTreeMap<String, String>, Error> {
    let rows = store::effective(ctx.store().reader(), Kind::Secret, repository, owner).await?;
    if rows.is_empty() {
        return Ok(BTreeMap::new());
    }
    let key = sealing::instance_key(ctx).await?;
    let mut out = BTreeMap::new();
    for row in rows {
        out.insert(row.name, sealing::open_for(&key, AAD, &row.value)?);
    }
    Ok(out)
}

/// The text of every secret a job of the repository can see, for [`mask`].
pub(crate) async fn mask_values(ctx: &Ctx, repository: RepoId) -> Result<Vec<String>, Error> {
    let Some(repo) = cove_store::repos::get(ctx.store().reader(), repository).await? else {
        return Ok(Vec::new());
    };
    let secrets = effective_secrets(ctx, repository, repo.owner_id).await?;
    let mut values = Vec::new();
    for value in secrets.into_values() {
        for part in std::iter::once(value.as_str()).chain(value.lines()) {
            let part = part.trim();
            if part.len() >= 3 && !values.iter().any(|v: &String| v == part) {
                values.push(part.to_owned());
            }
        }
    }
    // The longest first, so a secret that contains another one is masked as a whole.
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    Ok(values)
}

/// Replaces every occurrence of a value of `values` in `text` with [`MASK`].
pub fn mask(text: &str, values: &[String]) -> String {
    let mut out = text.to_owned();
    for value in values {
        if out.contains(value.as_str()) {
            out = out.replace(value.as_str(), MASK);
        }
    }
    out
}
