//! Deploy keys (E05.7): SSH keys bound to one repository, read-only or read-write.
//!
//! A deploy key is for a machine (a build server, a mirror) that needs one repository and nobody's account.
//! Signing in with it over SSH gives the [`Actor::DeployKey`], which reads the code of that repository, and
//! also pushes to it when the key is not read-only; it can do nothing else and sees no other repository,
//! public ones included (the decision is in `repos/access.rs`, `level_of`).
//!
//! | Function | Who may |
//! |---|---|
//! | [`add_deploy_key`], [`delete_deploy_key`], [`list_deploy_keys`], [`get_deploy_key`] | admins of the repository (they are part of its settings): the owner, admin collaborators, administrators, `System`; a token needs `write:repository` (`read:repository` for reading) |
//!
//! A key exists once on the instance: the same line cannot be a user key and a deploy key, nor the deploy
//! key of two repositories ([`codes::KEY_TAKEN`]). A new key is read-only unless it is asked for write
//! access. Deleting the repository deletes its deploy keys.

use cove_store::Timestamp;
use cove_store::ids::{RepoId, SshKeyId, UserId};
use cove_store::ssh_keys::{self as store, ListDeployKeys, NewDeployKey, SshKeyRow};
use serde::{Deserialize, Serialize};

use super::parse;
use super::{LAST_USED_GAP_MILLIS, check_title, default_title, refusal_code};
use crate::actor::{Actor, DeployKeyActor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{DeployKeyChange, Event};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// The most deploy keys one repository can have.
pub const DEPLOY_KEYS_PER_REPOSITORY_MAX: i64 = 50;

const DEPLOY_KEYS_LIST: &str = "deploy_keys";

/// A deploy key as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DeployKeyInfo {
    /// The id.
    pub id: SshKeyId,
    /// The repository it is bound to.
    pub repository: RepoId,
    /// The title (user content).
    pub title: String,
    /// The key type as OpenSSH names it, for example `ssh-ed25519`.
    pub key_type: String,
    /// The size in bits (256 for Ed25519 and the NIST P-256 curve).
    pub bits: u32,
    /// The SHA-256 fingerprint, `SHA256:` and 43 characters, as `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// The public key as `<type> <base64>`, without comment.
    pub public_key: String,
    /// Whether the key only reads; otherwise it may push too.
    pub read_only: bool,
    /// Who added it; `None` after that account was deleted.
    pub created_by: Option<UserId>,
    /// When it was added.
    pub created_at: Timestamp,
    /// When it was last used to sign in, to the minute; `None` never.
    pub last_used_at: Option<Timestamp>,
}

/// Input of [`add_deploy_key`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AddDeployKey {
    /// The repository.
    pub repo: RepoRef,
    /// The title: at most [`KEY_TITLE_MAX_LEN`](super::KEY_TITLE_MAX_LEN) characters, no control characters, spaces around it are
    /// removed. By default the comment of the key line, or the key type when there is none.
    #[serde(default)]
    pub title: Option<String>,
    /// The public key, one line of an OpenSSH `.pub` file.
    pub key: String,
    /// Whether the key may also push. Default: no, it only reads.
    #[serde(default)]
    pub write: bool,
}

/// Adds a deploy key to a repository. Needs admin access to the repository.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (of the repository); `Invalid` on `title`
/// (`too_long`, `invalid`) and `key` (`required`, `invalid`, `weak_key`, `unsupported_key_type`);
/// `Conflict` with [`codes::KEY_TAKEN`] (the key is on the instance already, as a user key or a deploy key)
/// or [`codes::LIMIT_REACHED`] ([`DEPLOY_KEYS_PER_REPOSITORY_MAX`] keys). Publishes
/// [`Event::DeployKeyAdded`].
pub async fn add_deploy_key(ctx: &Ctx, actor: &Actor, input: AddDeployKey) -> Result<DeployKeyInfo, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repository = granted.row().id;

    let mut v = Validation::new();
    let parsed = match input.key.trim() {
        "" => {
            v.check("key", Err(codes::REQUIRED));
            None
        }
        line => match parse::parse_line(line) {
            Ok(parsed) => Some(parsed),
            Err(refusal) => {
                v.check("key", Err(refusal_code(refusal)));
                None
            }
        },
    };
    let given = input.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if let Some(title) = given {
        v.check("title", check_title(title));
    }
    v.finish()?;
    let Some(parsed) = parsed else {
        return Err(Error::Internal);
    };
    let title = match given {
        Some(title) => title.to_owned(),
        None => default_title(&parsed),
    };
    let fingerprint = parsed.fingerprint();
    let public_key = parsed.canonical();
    let read_only = !input.write;

    if store::fingerprint_taken(uow.tx(), &fingerprint).await? {
        return Err(Error::conflict(codes::KEY_TAKEN));
    }
    if store::count_of_repository(uow.tx(), repository).await? >= DEPLOY_KEYS_PER_REPOSITORY_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let created_by = actor.user_id();
    let id = store::insert_deploy_key(
        uow.tx(),
        &NewDeployKey {
            repository_id: repository,
            created_by,
            read_only,
            title: &title,
            key_type: parsed.key_type,
            bits: i64::from(parsed.bits),
            fingerprint: &fingerprint,
            public_key: &public_key,
            now,
        },
    )
    .await
    .map_err(|error| {
        if error.is_conflict() {
            // Two requests added the same key at once.
            Error::conflict(codes::KEY_TAKEN)
        } else {
            Error::from(error)
        }
    })?;
    uow.publish(Event::DeployKeyAdded(DeployKeyChange::new(
        id,
        repository,
        parsed.key_type,
        fingerprint.clone(),
        read_only,
    )));
    uow.commit().await?;
    tracing::debug!(key = %id, repository = %repository, read_only, "deploy key added");
    Ok(DeployKeyInfo {
        id,
        repository,
        title,
        key_type: parsed.key_type.to_owned(),
        bits: parsed.bits,
        fingerprint,
        public_key,
        read_only,
        created_by,
        created_at: now,
        last_used_at: None,
    })
}

/// Lists the deploy keys of a repository, oldest first, one page at a time. Needs admin access to the
/// repository (a token with `read:repository` will do).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (of the repository); `Invalid` on `cursor`.
pub async fn list_deploy_keys(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<DeployKeyInfo>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Settings))
        .await?;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(DEPLOY_KEYS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_of_repository(
        ctx.store().reader(),
        &ListDeployKeys {
            repository: granted.row().id,
            after: after.map(SshKeyId::new),
            limit: limit + 1,
        },
    )
    .await?;
    let rows = rows
        .into_iter()
        .map(|row| Ok((row.id.get(), info_from_row(row)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |(key, _)| Cursor::encode(DEPLOY_KEYS_LIST, key),
        |(_, item)| item,
    ))
}

/// One deploy key of a repository. Needs admin access to the repository.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the repository, or no such key on it).
pub async fn get_deploy_key(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    key: SshKeyId,
) -> Result<DeployKeyInfo, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Settings))
        .await?;
    let found = store::get(ctx.store().reader(), key)
        .await?
        .filter(|found| found.repository_id == Some(granted.row().id))
        .ok_or(Error::NotFound)?;
    info_from_row(found)
}

/// Deletes a deploy key: it stops working at once. Needs admin access to the repository.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the repository, or no such key on it). Publishes
/// [`Event::DeployKeyDeleted`].
pub async fn delete_deploy_key(ctx: &Ctx, actor: &Actor, repo: RepoRef, key: SshKeyId) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repository = granted.row().id;
    let found = store::get(uow.tx(), key)
        .await?
        .filter(|found| found.repository_id == Some(repository))
        .ok_or(Error::NotFound)?;
    store::delete(uow.tx(), key).await?;
    uow.publish(Event::DeployKeyDeleted(DeployKeyChange::new(
        key,
        repository,
        &found.key_type,
        found.fingerprint.clone(),
        found.read_only,
    )));
    uow.commit().await?;
    tracing::debug!(key = %key, repository = %repository, "deploy key deleted");
    Ok(())
}

/// The actor a deploy key stands for, for a key known by its fingerprint (`SHA256:...`); also the key's
/// title for the greeting. Records the use at most once a minute. Call it when the client's signature has
/// been verified; use [`is_known_deploy_fingerprint`] to answer an offer.
///
/// Errors: `Unauthenticated` (no deploy key has this fingerprint).
pub async fn authenticate_deploy_fingerprint(ctx: &Ctx, fingerprint: &str) -> Result<(Actor, String), Error> {
    let found = store::find_deploy_key(ctx.store().reader(), fingerprint)
        .await?
        .ok_or(Error::Unauthenticated)?;
    let repository = found.repository_id.ok_or(Error::Unauthenticated)?;
    let now = ctx.now();
    let due = found
        .last_used_at
        .is_none_or(|last| now.as_unix_millis() - last.as_unix_millis() >= LAST_USED_GAP_MILLIS);
    if due {
        super::record_use(ctx, found.id).await;
    }
    let actor = Actor::DeployKey(DeployKeyActor::new(found.id, repository, !found.read_only));
    Ok((actor, found.title))
}

/// Whether a deploy key has this fingerprint: the answer to a client that only offers a key. Records no
/// use.
pub async fn is_known_deploy_fingerprint(ctx: &Ctx, fingerprint: &str) -> Result<bool, Error> {
    Ok(store::find_deploy_key(ctx.store().reader(), fingerprint)
        .await?
        .is_some())
}

fn info_from_row(row: SshKeyRow) -> Result<DeployKeyInfo, Error> {
    let repository = match (row.kind.as_str(), row.repository_id) {
        ("deploy", Some(repository)) => repository,
        _ => return Err(Error::NotFound),
    };
    Ok(DeployKeyInfo {
        id: row.id,
        repository,
        title: row.title,
        key_type: row.key_type,
        bits: u32::try_from(row.bits).map_err(|_| Error::Internal)?,
        fingerprint: row.fingerprint,
        public_key: row.public_key,
        read_only: row.read_only,
        created_by: row.created_by,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
    })
}
