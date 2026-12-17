//! SSH public keys of users (E06.8): add, list, get and delete, and the lookup the SSH server uses to
//! turn a presented key into an actor.
//!
//! # Keys
//!
//! A key is given as the one line of an OpenSSH `.pub` file (`ssh-ed25519 AAAA... comment`). The parser
//! (`parse.rs`) accepts `ssh-ed25519`, `ecdsa-sha2-nistp256/384/521`, `ssh-rsa` with at least 3072 bits,
//! `sk-ssh-ed25519@openssh.com` and `sk-ecdsa-sha2-nistp256@openssh.com`. DSA and shorter RSA keys are
//! refused as weak (`weak_key`), other types as `unsupported_key_type`, damaged lines as `invalid`. The
//! comment becomes the title unless one is given.
//!
//! The key is identified by its SHA-256 fingerprint, written as OpenSSH prints it (`SHA256:...`). A key
//! exists once on the whole instance: the table also takes the deploy keys of E05.7, and a key that is any
//! user's or any repository's already is a `Conflict` with [`codes::KEY_TAKEN`], whoever tries.
//!
//! # The SSH server
//!
//! [`authenticate`] takes the key blob the client offered (the SSH wire format, as in the public key
//! authentication request) and returns the [`Actor`] of the key's owner; disabled users and unknown keys
//! are `Unauthenticated`, not told apart. A successful lookup records the use at most once a minute.
//! Deploy keys are not found by it; they have their own lookup in `deploy.rs` (E05.7).
//!
//! Who may do what is decided in `policy.rs`. Deploy keys (E05.7, `deploy.rs`) are bound to a repository;
//! the repository access rules decide who manages them.

mod deploy;
pub(crate) mod parse;
pub(crate) mod policy;

pub use deploy::{
    AddDeployKey, DEPLOY_KEYS_PER_REPOSITORY_MAX, DeployKeyInfo, add_deploy_key,
    authenticate_deploy_fingerprint, delete_deploy_key, get_deploy_key, is_known_deploy_fingerprint,
    list_deploy_keys,
};

pub use parse::{MAX_KEY_LINE_BYTES, MAX_RSA_BITS, MIN_RSA_BITS, fingerprint};

use cove_store::Timestamp;
use cove_store::ids::{SshKeyId, UserId};
use cove_store::ssh_keys::{self as store, ListKeys, NewUserKey, SshKeyRow};
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, SshKeyChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::users::UserRef;
use parse::{ParsedKey, Refusal};

/// The longest key title, in characters.
pub const KEY_TITLE_MAX_LEN: usize = 100;
/// The most keys one user can have.
pub const KEYS_PER_USER_MAX: i64 = 100;

/// A use is recorded at most this often per key.
const LAST_USED_GAP_MILLIS: i64 = 60_000;
const KEYS_LIST: &str = "ssh_keys";

/// A key as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SshKeyInfo {
    /// The id.
    pub id: SshKeyId,
    /// The owner.
    pub user: UserId,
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
    /// When it was added.
    pub created_at: Timestamp,
    /// When it was last used to sign in, to the minute; `None` never.
    pub last_used_at: Option<Timestamp>,
}

/// Input of [`add_key`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct AddSshKey {
    /// Whose key: by default the acting user. Administrators and `System` may name anyone; `System` has to
    /// name one.
    #[serde(default)]
    pub user: Option<UserRef>,
    /// The title: at most [`KEY_TITLE_MAX_LEN`] characters, no control characters, spaces around it are
    /// removed. By default the comment of the key line, or the key type when there is none.
    #[serde(default)]
    pub title: Option<String>,
    /// The public key, one line of an OpenSSH `.pub` file.
    pub key: String,
}

/// Filter of [`list_keys`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct SshKeyQuery {
    /// Whose keys: by default the acting user's.
    #[serde(default)]
    pub user: Option<UserRef>,
}

/// Adds a key to a user.
///
/// Users add to their own account; administrators and `System` to anyone's. A token needs `write:user`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `user` (`required`), `title`
/// (`too_long`, `invalid`) and `key` (`required`, `invalid`: not a public key line, `weak_key`,
/// `unsupported_key_type`); `Conflict` with [`codes::KEY_TAKEN`] (the key is on the instance already) or
/// [`codes::LIMIT_REACHED`] (the user has [`KEYS_PER_USER_MAX`] keys).
pub async fn add_key(ctx: &Ctx, actor: &Actor, input: AddSshKey) -> Result<SshKeyInfo, Error> {
    add_key_from(ctx, actor, input, None).await
}

/// [`add_key`] for a key that an authentication source delivered (`auth_source`: the source's id): the
/// synchronisation of the source may remove it again; keys people add themselves are never touched by it.
pub(crate) async fn add_key_from(
    ctx: &Ctx,
    actor: &Actor,
    input: AddSshKey,
    auth_source: Option<i64>,
) -> Result<SshKeyInfo, Error> {
    policy::signed_in(actor)?;
    let owner = match (&input.user, actor.user_id()) {
        (Some(user), _) => load_user(ctx, user).await?,
        (None, Some(id)) => load_user(ctx, &UserRef::Id(id)).await?,
        (None, None) => return Err(Error::invalid("user", codes::REQUIRED)),
    };
    policy::access(actor, owner.id, Access::Write)?;
    if owner.state != "active" {
        return Err(Error::Forbidden);
    }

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

    let mut uow = ctx.write(actor).await?;
    if store::fingerprint_taken(uow.tx(), &fingerprint).await? {
        return Err(Error::conflict(codes::KEY_TAKEN));
    }
    if store::count_of_user(uow.tx(), owner.id).await? >= KEYS_PER_USER_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let id = store::insert_user_key(
        uow.tx(),
        &NewUserKey {
            user_id: owner.id,
            title: &title,
            key_type: parsed.key_type,
            bits: i64::from(parsed.bits),
            fingerprint: &fingerprint,
            public_key: &public_key,
            now,
            auth_source_id: auth_source,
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
    uow.publish(Event::SshKeyAdded(SshKeyChange::new(
        id,
        owner.id,
        parsed.key_type,
        fingerprint.clone(),
    )));
    uow.commit().await?;
    tracing::debug!(key = %id, user = %owner.id, "ssh key added");
    Ok(SshKeyInfo {
        id,
        user: owner.id,
        title,
        key_type: parsed.key_type.to_owned(),
        bits: parsed.bits,
        fingerprint,
        public_key,
        created_at: now,
        last_used_at: None,
    })
}

/// The public keys of the user `name`, one per line, for `/<name>.keys` (Gitea's URL, E18.10). Public keys
/// are public: no sign-in is needed, a disabled user's keys are not served. At most 1,000 keys.
///
/// Errors: `NotFound` (no such user, or a disabled one).
pub async fn public_keys_of(ctx: &Ctx, name: &str) -> Result<Vec<String>, Error> {
    let row = load_user(ctx, &UserRef::Name(name.to_owned())).await?;
    if row.state == "disabled" {
        return Err(Error::NotFound);
    }
    let rows = store::list_of_user(
        ctx.store().reader(),
        &ListKeys {
            user: row.id,
            after: None,
            limit: 1000,
        },
    )
    .await?;
    Ok(rows.into_iter().map(|r| r.public_key).collect())
}

/// The fingerprint of a public key line, `None` when it is no acceptable key.
pub(crate) fn fingerprint_of_line(line: &str) -> Option<String> {
    parse::parse_line(line).ok().map(|parsed| parsed.fingerprint())
}

/// Lists a user's keys, oldest first, one page at a time. Users list their own keys; administrators and
/// `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `cursor`, `user`
/// (`required` for `System` without one).
pub async fn list_keys(
    ctx: &Ctx,
    actor: &Actor,
    query: SshKeyQuery,
    page: PageRequest,
) -> Result<Page<SshKeyInfo>, Error> {
    policy::signed_in(actor)?;
    let owner = match (&query.user, actor.user_id()) {
        (Some(user), _) => load_user(ctx, user).await?.id,
        (None, Some(id)) => id,
        (None, None) => return Err(Error::invalid("user", codes::REQUIRED)),
    };
    policy::access(actor, owner, Access::Read)?;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(KEYS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_of_user(
        ctx.store().reader(),
        &ListKeys {
            user: owner,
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
        |(key, _)| Cursor::encode(KEYS_LIST, key),
        |(_, item)| item,
    ))
}

/// One key. Visible to its owner, to administrators and to `System`; anyone else learns `NotFound`.
///
/// Errors: `Unauthenticated`, `NotFound`.
pub async fn get_key(ctx: &Ctx, actor: &Actor, key: SshKeyId) -> Result<SshKeyInfo, Error> {
    policy::signed_in(actor)?;
    let row = store::get(ctx.store().reader(), key)
        .await?
        .ok_or(Error::NotFound)?;
    let owner = user_key_owner(&row)?;
    policy::access_existing(actor, owner, Access::Read)?;
    info_from_row(row)
}

/// Deletes a key: it stops working at once. Users delete their own keys; administrators and `System`
/// anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such key, or not the actor's to know).
pub async fn delete_key(ctx: &Ctx, actor: &Actor, key: SshKeyId) -> Result<(), Error> {
    policy::signed_in(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get(uow.tx(), key).await?.ok_or(Error::NotFound)?;
    let owner = user_key_owner(&row)?;
    policy::access_existing(actor, owner, Access::Write)?;
    store::delete(uow.tx(), key).await?;
    uow.publish(Event::SshKeyDeleted(SshKeyChange::new(
        key,
        owner,
        &row.key_type,
        row.fingerprint.clone(),
    )));
    uow.commit().await?;
    tracing::debug!(key = %key, user = %owner, "ssh key deleted");
    Ok(())
}

/// The actor a key offered to the SSH server stands for: `key` is the key blob in the SSH wire format, as
/// the client sends it in the public key authentication request (the bytes inside the base64 of a `.pub`
/// file). Returns [`Actor::User`] of the key's owner.
///
/// An unknown key and one of a disabled user are both `Unauthenticated`. The use is recorded at most once a
/// minute per key. Call it when the client's signature has been verified, not for the mere offer (a key
/// that is only offered has proved nothing); use [`is_known`] to answer an offer.
///
/// Errors: `Unauthenticated`.
pub async fn authenticate(ctx: &Ctx, key: &[u8]) -> Result<Actor, Error> {
    authenticate_fingerprint(ctx, &fingerprint(key)).await
}

/// Like [`authenticate`], for a key known by its fingerprint (`SHA256:...`).
///
/// Errors: `Unauthenticated`.
pub async fn authenticate_fingerprint(ctx: &Ctx, fingerprint: &str) -> Result<Actor, Error> {
    let found = store::find_user_key(ctx.store().reader(), fingerprint)
        .await?
        .ok_or(Error::Unauthenticated)?;
    let owner = found.key.user_id.ok_or(Error::Unauthenticated)?;
    if found.owner_state != "active" {
        return Err(Error::Unauthenticated);
    }
    let now = ctx.now();
    let due = found
        .key
        .last_used_at
        .is_none_or(|last| now.as_unix_millis() - last.as_unix_millis() >= LAST_USED_GAP_MILLIS);
    if due {
        record_use(ctx, found.key.id).await;
    }
    Ok(Actor::User(UserActor::new(owner, found.owner_is_admin)))
}

/// Whether a user key with this blob exists and its owner is active: the answer to a client that only
/// offers a key before it signs. Records no use.
pub async fn is_known(ctx: &Ctx, key: &[u8]) -> Result<bool, Error> {
    is_known_fingerprint(ctx, &fingerprint(key)).await
}

/// Like [`is_known`], for a key known by its fingerprint (`SHA256:...`).
pub async fn is_known_fingerprint(ctx: &Ctx, fingerprint: &str) -> Result<bool, Error> {
    let found = store::find_user_key(ctx.store().reader(), fingerprint).await?;
    Ok(found.is_some_and(|found| found.owner_state == "active"))
}

/// Records a use of a key now, at most once a minute. [`authenticate`] does it; the SSH server calls it
/// itself only for a key it resolved otherwise. A failure is logged and does not fail the caller.
pub async fn record_use(ctx: &Ctx, key: SshKeyId) {
    let now = ctx.now();
    let result = async {
        let mut tx = ctx.store().write().await?;
        store::touch(&mut tx, key, now, LAST_USED_GAP_MILLIS).await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(key = %key, %error, "could not record the use of an ssh key");
    }
}

fn refusal_code(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Malformed => codes::INVALID,
        Refusal::Unsupported => codes::UNSUPPORTED_KEY_TYPE,
        Refusal::Weak => codes::WEAK_KEY,
    }
}

fn check_title(title: &str) -> Result<(), &'static str> {
    if title.chars().count() > KEY_TITLE_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if title.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// The comment of the key line, cleaned and cut to length; the key type when there is none.
fn default_title(key: &ParsedKey) -> String {
    let comment: String = key
        .comment
        .chars()
        .filter(|c| !c.is_control())
        .take(KEY_TITLE_MAX_LEN)
        .collect();
    let comment = comment.trim();
    if comment.is_empty() {
        key.key_type.to_owned()
    } else {
        comment.to_owned()
    }
}

fn user_key_owner(row: &SshKeyRow) -> Result<UserId, Error> {
    // Deploy keys belong to a repository and are not handled here.
    match (row.kind.as_str(), row.user_id) {
        ("user", Some(user)) => Ok(user),
        _ => Err(Error::NotFound),
    }
}

fn info_from_row(row: SshKeyRow) -> Result<SshKeyInfo, Error> {
    let user = user_key_owner(&row)?;
    Ok(SshKeyInfo {
        id: row.id,
        user,
        title: row.title,
        key_type: row.key_type,
        bits: u32::try_from(row.bits).map_err(|_| Error::Internal)?,
        fingerprint: row.fingerprint,
        public_key: row.public_key,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
    })
}

pub(crate) async fn load_user(ctx: &Ctx, user: &UserRef) -> Result<cove_store::users::UserRow, Error> {
    let reader = ctx.store().reader();
    let row = match user {
        UserRef::Id(id) => user_store::get(reader, *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(reader, &name.to_lowercase()).await?,
    };
    row.ok_or(Error::NotFound)
}
