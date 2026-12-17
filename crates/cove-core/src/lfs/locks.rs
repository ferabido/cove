//! File locks (E19.3): the locks API of Git LFS. A lock names a path of a repository and the user who holds
//! it; at most one lock per path. A push that changes a locked path is refused unless the holder pushes
//! (see [`refused_paths`], called from the receive hooks).

use cove_store::ids::{RepoId, UserId};
use cove_store::lfs::{self as store, LfsLockRow};
use serde::Serialize;

use super::objects::settings_access;
use super::require_enabled;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::git_auth::GitAccess;
use crate::repos::RepoRef;

/// The longest path of a lock, in bytes.
pub const MAX_PATH_BYTES: usize = 4096;

/// The most locks one list answers.
pub const MAX_LIST: u32 = 100;

/// A lock as clients see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Lock {
    /// The id (decimal text, as the protocol has it).
    pub id: String,
    /// The locked path.
    pub path: String,
    /// When it was locked (RFC 3339).
    pub locked_at: String,
    /// The holder's user name; empty when the account is gone.
    pub owner: String,
    /// The holder.
    #[serde(skip)]
    pub owner_id: Option<UserId>,
    /// The reference named when it was locked.
    pub ref_name: String,
}

async fn lock_of(ctx: &Ctx, row: LfsLockRow) -> Result<Lock, Error> {
    let owner = match row.owner_id {
        Some(id) => cove_store::users::get(ctx.store().reader(), id)
            .await?
            .map(|u| u.name)
            .unwrap_or_default(),
        None => String::new(),
    };
    Ok(Lock {
        id: row.id.to_string(),
        path: row.path,
        locked_at: row.created_at.to_string(),
        owner,
        owner_id: row.owner_id,
        ref_name: row.ref_name,
    })
}

fn clean_path(path: &str) -> Result<&str, Error> {
    let bad = path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.ends_with('/')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        Err(Error::invalid("path", codes::INVALID))
    } else {
        Ok(path)
    }
}

/// The result of [`create_lock`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockCreated {
    /// The lock was made.
    Created(Lock),
    /// The path is locked already; this is the lock.
    Exists(Lock),
}

/// Locks `path` for the actor.
///
/// Errors: `Forbidden` for an actor that is no user (a deploy key); `Invalid` on `path`; `Conflict`
/// [`lfs_codes::DISABLED`].
pub async fn create_lock(
    ctx: &Ctx,
    access: &GitAccess,
    path: &str,
    ref_name: Option<&str>,
) -> Result<LockCreated, Error> {
    require_enabled(ctx)?;
    let path = clean_path(path)?;
    let user = access.actor.user_id().ok_or(Error::Forbidden)?;
    let repo = access.repository.id;
    let mut uow = ctx.write(&access.actor).await?;
    if let Some(row) = store::lock_by_path(uow.tx(), repo, path).await? {
        drop(uow);
        return Ok(LockCreated::Exists(lock_of(ctx, row).await?));
    }
    let now = uow.now();
    let row = store::lock(
        uow.tx(),
        repo,
        path,
        user,
        ref_name
            .unwrap_or("")
            .chars()
            .take(255)
            .collect::<String>()
            .as_str(),
        now,
    )
    .await?;
    uow.commit().await?;
    Ok(LockCreated::Created(lock_of(ctx, row).await?))
}

/// What a list of locks asks for.
#[derive(Clone, Debug, Default)]
pub struct LockQuery {
    /// Only the lock on this path.
    pub path: Option<String>,
    /// Only the lock with this id.
    pub id: Option<String>,
    /// Continue after this lock id (the `next_cursor` of the last answer).
    pub cursor: Option<String>,
    /// How many; at most [`MAX_LIST`].
    pub limit: Option<u32>,
}

/// A page of locks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockPage {
    /// The locks, oldest first.
    pub locks: Vec<Lock>,
    /// The cursor of the next page.
    pub next_cursor: Option<String>,
}

async fn page(
    ctx: &Ctx,
    repo: RepoId,
    query: &LockQuery,
) -> Result<(Vec<LfsLockRow>, Option<String>), Error> {
    let after = match &query.cursor {
        Some(cursor) => cursor
            .parse::<i64>()
            .map_err(|_| Error::invalid("cursor", codes::INVALID))?,
        None => 0,
    };
    let limit = query.limit.unwrap_or(MAX_LIST).clamp(1, MAX_LIST);
    let mut rows = if let Some(id) = &query.id {
        let id = id
            .parse::<i64>()
            .map_err(|_| Error::invalid("id", codes::INVALID))?;
        store::lock_by_id(ctx.store().reader(), repo, id)
            .await?
            .into_iter()
            .collect()
    } else {
        store::locks(
            ctx.store().reader(),
            repo,
            query.path.as_deref(),
            after,
            limit + 1,
        )
        .await?
    };
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last().map(|r| r.id.to_string())
    } else {
        None
    };
    Ok((rows, next))
}

/// The locks of the repository.
///
/// Errors: `Invalid` on `cursor` and `id`.
pub async fn list_locks(ctx: &Ctx, access: &GitAccess, query: LockQuery) -> Result<LockPage, Error> {
    require_enabled(ctx)?;
    let (rows, next_cursor) = page(ctx, access.repository.id, &query).await?;
    let mut locks = Vec::with_capacity(rows.len());
    for row in rows {
        locks.push(lock_of(ctx, row).await?);
    }
    Ok(LockPage { locks, next_cursor })
}

/// The locks split by holder: `ours` are the actor's, `theirs` are everybody else's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedLocks {
    /// The actor's locks.
    pub ours: Vec<Lock>,
    /// The locks of others.
    pub theirs: Vec<Lock>,
    /// The cursor of the next page.
    pub next_cursor: Option<String>,
}

/// The locks of the repository, told apart by who holds them (what `git lfs push` asks before it sends).
pub async fn verify_locks(ctx: &Ctx, access: &GitAccess, query: LockQuery) -> Result<VerifiedLocks, Error> {
    let page = list_locks(ctx, access, query).await?;
    let me = access.actor.user_id();
    let (ours, theirs) = page
        .locks
        .into_iter()
        .partition(|lock| me.is_some() && lock.owner_id == me);
    Ok(VerifiedLocks {
        ours,
        theirs,
        next_cursor: page.next_cursor,
    })
}

/// Removes a lock: its holder, and with `force` whoever administers the repository.
///
/// Errors: `NotFound` (no such lock), `Forbidden` (somebody else's lock without force or without the right
/// to force), `Invalid` on `id`.
pub async fn unlock(ctx: &Ctx, access: &GitAccess, id: &str, force: bool) -> Result<Lock, Error> {
    require_enabled(ctx)?;
    let id = id.parse::<i64>().map_err(|_| Error::NotFound)?;
    let repo = access.repository.id;
    let row = store::lock_by_id(ctx.store().reader(), repo, id)
        .await?
        .ok_or(Error::NotFound)?;
    let own = row.owner_id.is_some() && row.owner_id == access.actor.user_id();
    if !own
        && !(force
            && settings_access(ctx, &access.actor, &RepoRef::Id(repo), true)
                .await
                .is_ok())
    {
        return Err(Error::Forbidden);
    }
    let lock = lock_of(ctx, row).await?;
    let mut uow = ctx.write(&access.actor).await?;
    store::unlock(uow.tx(), repo, id).await?;
    uow.commit().await?;
    Ok(lock)
}

/// The locks of the repository for the web page and the tools: every lock, a page at a time, for an actor
/// who may read the settings.
pub async fn list_repository_locks(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    query: LockQuery,
) -> Result<LockPage, Error> {
    let id = settings_access(ctx, actor, &repo, false).await?;
    let (rows, next_cursor) = page(ctx, id, &query).await?;
    let mut locks = Vec::with_capacity(rows.len());
    for row in rows {
        locks.push(lock_of(ctx, row).await?);
    }
    Ok(LockPage { locks, next_cursor })
}

/// Removes a lock of the repository whatever its holder (the settings of the repository, write).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn force_unlock(ctx: &Ctx, actor: &Actor, repo: RepoRef, id: &str) -> Result<Lock, Error> {
    let repo_id = settings_access(ctx, actor, &repo, true).await?;
    let id = id.parse::<i64>().map_err(|_| Error::NotFound)?;
    let row = store::lock_by_id(ctx.store().reader(), repo_id, id)
        .await?
        .ok_or(Error::NotFound)?;
    let lock = lock_of(ctx, row).await?;
    let mut uow = ctx.write(actor).await?;
    store::unlock(uow.tx(), repo_id, id).await?;
    uow.commit().await?;
    Ok(lock)
}

/// The paths among `paths` that somebody other than `actor` has locked, with the holder's name, for the
/// push check. At most `limit` are returned.
pub(crate) async fn refused_paths(
    ctx: &Ctx,
    repo: RepoId,
    actor: &Actor,
    paths: &[String],
    limit: usize,
) -> Result<Vec<(String, String)>, Error> {
    let me = actor.user_id();
    let mut refused = Vec::new();
    for chunk in paths.chunks(400) {
        let rows = store::locks_on_paths(ctx.store().reader(), repo, chunk, 400).await?;
        for row in rows {
            if me.is_some() && row.owner_id == me {
                continue;
            }
            let path = row.path.clone();
            let lock = lock_of(ctx, row).await?;
            refused.push((path, lock.owner));
            if refused.len() >= limit {
                return Ok(refused);
            }
        }
    }
    Ok(refused)
}

/// Whether the repository has any lock (the push check is skipped when it has none).
pub(crate) async fn has_locks(ctx: &Ctx, repo: RepoId) -> Result<bool, Error> {
    Ok(store::lock_count(ctx.store().reader(), repo).await? > 0)
}
