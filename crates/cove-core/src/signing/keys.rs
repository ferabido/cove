//! Signing keys of users (E20.4): OpenPGP public keys and SSH signing keys, with the addresses of their
//! user IDs checked against the owner's verified addresses.
//!
//! An OpenPGP key is given armored. It is read and its self-signatures are checked ([`super::openpgp`]);
//! only user IDs with a valid self-certification count, and an address is `verified` when the owner has the
//! same address verified. A secret key is refused (`secret_key`). Adding a key that the owner has already
//! replaces its material (a new expiry date or a revocation takes effect). An SSH signing key is a public
//! key line, or an existing key of the SSH key store marked for signing (`ssh_key`).
//!
//! Every change raises the version of the key set, which makes cached verification results stale.

use cove_store::Timestamp;
use cove_store::ids::{SigningKeyId, SshKeyId, UserId};
use cove_store::signing::{self as store, NewSigningKey, SigningKeyRow};
use cove_store::ssh_keys as ssh_store;
use serde::{Deserialize, Serialize};

use super::openpgp::{PgpError, PublicKey};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, SigningKeyChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::ssh_keys::parse::{Refusal, parse_line};
use crate::ssh_keys::{KEY_TITLE_MAX_LEN, load_user, policy};
use crate::users::UserRef;

/// The most signing keys one user can have.
pub const SIGNING_KEYS_PER_USER_MAX: i64 = 50;
const KEYS_LIST: &str = "signing_keys";

/// An address of a key's user ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct KeyAddress {
    /// The address, lower case.
    pub email: String,
    /// The owner has this address verified.
    pub verified: bool,
}

/// A signing key as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SigningKeyInfo {
    /// The id.
    pub id: i64,
    /// The owner.
    pub user: UserId,
    /// `openpgp` or `ssh`.
    pub kind: String,
    /// The title (user content).
    pub title: String,
    /// OpenPGP: 40 upper-case hexadecimal digits; SSH: `SHA256:...`.
    pub fingerprint: String,
    /// The key type (`ed25519`, `rsa`, `ecdsa-p256`, `ssh-ed25519`, ...).
    pub key_type: String,
    /// The size in bits.
    pub bits: u32,
    /// The armored key (OpenPGP) or the public key line (SSH).
    pub public_key: String,
    /// The key of the SSH key store this one was marked from.
    pub ssh_key: Option<SshKeyId>,
    /// The addresses of an OpenPGP key's user IDs.
    pub addresses: Vec<KeyAddress>,
    /// When it was added.
    pub created_at: Timestamp,
}

/// Input of [`add_signing_key`]: give `key` or `ssh_key`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct AddSigningKey {
    /// Whose key: by default the acting user.
    #[serde(default)]
    pub user: Option<UserRef>,
    /// The title, by default the primary user ID or the comment of the key line.
    #[serde(default)]
    pub title: Option<String>,
    /// An armored OpenPGP public key block, or one SSH public key line.
    #[serde(default)]
    pub key: Option<String>,
    /// Mark this key of the SSH key store (the id of `list_ssh_keys`) for signing.
    #[serde(default)]
    pub ssh_key: Option<i64>,
}

/// What is read from a key before it is stored.
struct Prepared {
    kind: &'static str,
    fingerprint: String,
    key_type: String,
    bits: i64,
    public_key: String,
    key_ids: Vec<String>,
    emails: Vec<String>,
    default_title: String,
}

fn prepare_pgp(text: &str) -> Result<Prepared, &'static str> {
    let key = PublicKey::parse(text).map_err(|e| match e {
        PgpError::SecretKey => codes::SECRET_KEY,
        PgpError::Unsupported => codes::UNSUPPORTED_KEY_TYPE,
        _ => codes::INVALID,
    })?;
    let key_ids = key.signing_key_ids();
    if key_ids.is_empty() {
        return Err(codes::UNSUPPORTED_KEY_TYPE);
    }
    let title = key
        .user_ids
        .iter()
        .find(|u| u.certified)
        .map(|u| u.text.clone())
        .unwrap_or_else(|| key.fingerprint_hex());
    Ok(Prepared {
        kind: "openpgp",
        fingerprint: key.fingerprint_hex(),
        key_type: key.primary.type_name().to_owned(),
        bits: i64::from(key.primary.bits),
        public_key: text.trim().replace("\r\n", "\n"),
        key_ids,
        emails: key.emails(),
        default_title: title,
    })
}

fn prepare_ssh(line: &str) -> Result<Prepared, &'static str> {
    let parsed = parse_line(line).map_err(|r| match r {
        Refusal::Malformed => codes::INVALID,
        Refusal::Unsupported => codes::UNSUPPORTED_KEY_TYPE,
        Refusal::Weak => codes::WEAK_KEY,
    })?;
    let fingerprint = parsed.fingerprint();
    let title = if parsed.comment.trim().is_empty() {
        parsed.key_type.to_owned()
    } else {
        parsed.comment.clone()
    };
    Ok(Prepared {
        kind: "ssh",
        key_ids: vec![fingerprint.clone()],
        fingerprint,
        key_type: parsed.key_type.to_owned(),
        bits: i64::from(parsed.bits),
        public_key: parsed.canonical(),
        emails: Vec::new(),
        default_title: title,
    })
}

fn clean_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(KEY_TITLE_MAX_LEN)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Registers a signing key.
///
/// Users add to their own account; administrators and `System` to anyone's (a token needs `write:user`).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user, or the `ssh_key`); `Invalid` on `key`
/// (`required`, `invalid`, `secret_key`, `weak_key`, `unsupported_key_type`) and `title` (`too_long`,
/// `invalid`); `Conflict` [`codes::KEY_TAKEN`] (another account has the key) or [`codes::LIMIT_REACHED`].
pub async fn add_signing_key(
    ctx: &Ctx,
    actor: &Actor,
    input: AddSigningKey,
) -> Result<SigningKeyInfo, Error> {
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
    let given = input.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if let Some(title) = given {
        if title.chars().count() > KEY_TITLE_MAX_LEN {
            v.check("title", Err(codes::TOO_LONG));
        } else if title.chars().any(char::is_control) {
            v.check("title", Err(codes::INVALID));
        }
    }
    let mut ssh_key_id = None;
    let prepared = match (&input.key, input.ssh_key) {
        (_, Some(id)) => {
            let row = ssh_store::get(ctx.store().reader(), SshKeyId::new(id))
                .await?
                .ok_or(Error::NotFound)?;
            if row.kind != "user" || row.user_id != Some(owner.id) {
                return Err(Error::NotFound);
            }
            ssh_key_id = Some(row.id);
            prepare_ssh(&row.public_key).ok()
        }
        (Some(key), None) if !key.trim().is_empty() => {
            let text = key.trim();
            let result = if text.starts_with("-----BEGIN PGP") {
                prepare_pgp(text)
            } else {
                prepare_ssh(text)
            };
            match result {
                Ok(p) => Some(p),
                Err(code) => {
                    v.check("key", Err(code));
                    None
                }
            }
        }
        _ => {
            v.check("key", Err(codes::REQUIRED));
            None
        }
    };
    v.finish()?;
    let prepared = prepared.ok_or(Error::Internal)?;
    let title = given.map_or_else(|| clean_title(&prepared.default_title), str::to_owned);
    let title = if title.is_empty() {
        prepared.kind.to_owned()
    } else {
        title
    };

    let verified_addresses = store::verified_addresses(ctx.store().reader(), owner.id).await?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let existing = store::find_by_fingerprint(uow.tx(), &prepared.fingerprint).await?;
    let id = match existing {
        Some(row) if row.user_id == owner.id => {
            store::replace_material(
                uow.tx(),
                row.id,
                &prepared.key_type,
                prepared.bits,
                &prepared.public_key,
            )
            .await?;
            row.id
        }
        Some(_) => return Err(Error::conflict(codes::KEY_TAKEN)),
        None => {
            if store::count_of_user(uow.tx(), owner.id).await? >= SIGNING_KEYS_PER_USER_MAX {
                return Err(Error::conflict(codes::LIMIT_REACHED));
            }
            store::insert(
                uow.tx(),
                &NewSigningKey {
                    user_id: owner.id,
                    kind: prepared.kind,
                    title: &title,
                    fingerprint: &prepared.fingerprint,
                    key_type: &prepared.key_type,
                    bits: prepared.bits,
                    public_key: &prepared.public_key,
                    ssh_key_id,
                    now,
                },
            )
            .await
            .map_err(|e| {
                if e.is_conflict() {
                    Error::conflict(codes::KEY_TAKEN)
                } else {
                    Error::from(e)
                }
            })?
        }
    };
    for key_id in &prepared.key_ids {
        store::add_key_id(uow.tx(), id, key_id).await?;
    }
    for email in &prepared.emails {
        store::add_email(uow.tx(), id, email, verified_addresses.contains(email)).await?;
    }
    store::bump_key_set_version(uow.tx(), now).await?;
    uow.publish(Event::SigningKeyAdded(SigningKeyChange::new(
        id.get(),
        owner.id,
        prepared.kind,
        prepared.fingerprint.clone(),
    )));
    uow.commit().await?;
    get_signing_key(ctx, actor, id.get()).await
}

/// Lists a user's signing keys, oldest first.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `cursor`.
pub async fn list_signing_keys(
    ctx: &Ctx,
    actor: &Actor,
    user: Option<UserRef>,
    page: PageRequest,
) -> Result<Page<SigningKeyInfo>, Error> {
    policy::signed_in(actor)?;
    let owner = match (&user, actor.user_id()) {
        (Some(user), _) => load_user(ctx, user).await?.id,
        (None, Some(id)) => id,
        (None, None) => return Err(Error::invalid("user", codes::REQUIRED)),
    };
    policy::access(actor, owner, Access::Read)?;
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode(KEYS_LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list_of_user(
        ctx.store().reader(),
        owner,
        after.map(SigningKeyId::new),
        limit + 1,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push((row.id.get(), info_of(ctx, row).await?));
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(id, _)| Cursor::encode(KEYS_LIST, id),
        |(_, i)| i,
    ))
}

/// One signing key, visible to its owner and to administrators.
///
/// Errors: `Unauthenticated`, `NotFound`.
pub async fn get_signing_key(ctx: &Ctx, actor: &Actor, key: i64) -> Result<SigningKeyInfo, Error> {
    policy::signed_in(actor)?;
    let row = store::get(ctx.store().reader(), SigningKeyId::new(key))
        .await?
        .ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id, Access::Read)?;
    info_of(ctx, row).await
}

/// Deletes a signing key; signatures made with it stop verifying at once.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn delete_signing_key(ctx: &Ctx, actor: &Actor, key: i64) -> Result<(), Error> {
    policy::signed_in(actor)?;
    let mut uow = ctx.write(actor).await?;
    let id = SigningKeyId::new(key);
    let row = store::get(uow.tx(), id).await?.ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id, Access::Write)?;
    store::delete(uow.tx(), id).await?;
    let now = uow.now();
    store::bump_key_set_version(uow.tx(), now).await?;
    uow.publish(Event::SigningKeyDeleted(SigningKeyChange::new(
        key,
        row.user_id,
        row.kind.clone(),
        row.fingerprint.clone(),
    )));
    uow.commit().await?;
    Ok(())
}

async fn info_of(ctx: &Ctx, row: SigningKeyRow) -> Result<SigningKeyInfo, Error> {
    let emails = store::emails_of(ctx.store().reader(), row.id).await?;
    Ok(SigningKeyInfo {
        id: row.id.get(),
        user: row.user_id,
        kind: row.kind,
        title: row.title,
        fingerprint: row.fingerprint,
        key_type: row.key_type,
        bits: u32::try_from(row.bits).unwrap_or(0),
        public_key: row.public_key,
        ssh_key: row.ssh_key_id,
        addresses: emails
            .into_iter()
            .map(|e| KeyAddress {
                email: e.email,
                verified: e.verified,
            })
            .collect(),
        created_at: row.created_at,
    })
}
