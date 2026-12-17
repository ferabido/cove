//! Access tokens (E04.2): create, list and revoke tokens, and resolve a presented token value to an actor.
//!
//! A token has a name, [`Scopes`] (Gitea's names), an optional expiry, an optional restriction to listed
//! repositories and a read-only flag. Its value is `cove_` followed by 40 base62 characters from the
//! system's random source, shown exactly once by [`create_token`] in a [`TokenSecret`]. Only a SHA-256 hash
//! of the value (a fast hash is right: the value has full entropy) and an 8-character lookup prefix are
//! stored; hashes are compared in constant time. The value is never logged, stored, returned again or part
//! of an event. Who may do what is decided in `policy.rs`.

mod policy;

use crate::security_log::{NewEntry, kinds};
use std::fmt;

use cove_store::Timestamp;
use cove_store::ids::{GrantId, RepoId, TokenId, UserId};
use cove_store::tokens::{self as store, Candidate, ListTokens, NewToken, TokenRow};
use cove_store::users as user_store;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::actor::{Access, Actor, Scopes, TokenActor, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos;
use crate::uow::UnitOfWork;
use crate::users::UserRef;

/// The longest token name, in characters.
pub const TOKEN_NAME_MAX_LEN: usize = 100;
/// The most repositories one token can be restricted to.
pub const TOKEN_REPOSITORIES_MAX: usize = 1000;

const VALUE_PREFIX: &str = "cove_";
const RANDOM_LEN: usize = 40;
const LOOKUP_LEN: usize = 8;
/// A use is recorded at most this often per token.
const LAST_USED_GAP_MILLIS: i64 = 60_000;
const TOKENS_LIST: &str = "tokens";
const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A token value, as shown once when the token is created. `Debug` prints `TokenSecret(***)`; it has no
/// `Display` and no `Deserialize`. It does implement `Serialize` (the value as a string) so an interface
/// can hand it to the person who just created the token: that is the one place a value leaves the server.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenSecret(String);

impl TokenSecret {
    /// The value, to show to the person who created the token.
    pub fn expose(&self) -> &str {
        &self.0
    }

    fn generate() -> Result<Self, Error> {
        let mut value = String::with_capacity(VALUE_PREFIX.len() + RANDOM_LEN);
        value.push_str(VALUE_PREFIX);
        let mut bytes = [0u8; 64];
        let mut chosen = 0;
        while chosen < RANDOM_LEN {
            getrandom::fill(&mut bytes).map_err(|error| {
                tracing::error!(%error, "no randomness for an access token");
                Error::Internal
            })?;
            for byte in bytes {
                // 248 = 4 * 62: larger bytes are skipped, so every character is equally likely.
                if byte < 248 && chosen < RANDOM_LEN {
                    value.push(char::from(BASE62[usize::from(byte % 62)]));
                    chosen += 1;
                }
            }
        }
        Ok(Self(value))
    }
}

impl fmt::Debug for TokenSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenSecret(***)")
    }
}

impl Serialize for TokenSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// A token as listed: everything but its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TokenInfo {
    /// The id.
    pub id: TokenId,
    /// The owner.
    pub user: UserId,
    /// The name, unique per user without regard to case.
    pub name: String,
    /// The start of the value, to recognize the token: `cove_` and the first 8 characters.
    pub prefix: String,
    /// The scopes.
    pub scopes: Scopes,
    /// Whether the token may only read, whatever its scopes say.
    pub read_only: bool,
    /// The repositories the token is restricted to; `None` when it is not restricted.
    pub repositories: Option<Vec<RepoId>>,
    /// When it expires; `None` never.
    pub expires_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last used, to the minute; `None` never.
    pub last_used_at: Option<Timestamp>,
}

/// The result of [`create_token`]: the token and its value, which is never available again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CreatedToken {
    /// The token's data.
    pub token: TokenInfo,
    /// The value, shown only now.
    pub secret: TokenSecret,
}

/// Input of [`create_token`]. Build it with `..Default::default()`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateToken {
    /// Whose token: by default the acting user. Administrators and `System` may name anyone; `System` has
    /// to name one.
    #[serde(default)]
    pub user: Option<UserRef>,
    /// The name: not empty, at most [`TOKEN_NAME_MAX_LEN`] characters, no control characters; spaces around
    /// it are removed. Unique per user without regard to case.
    pub name: String,
    /// The scopes (Gitea's names); at least one.
    #[serde(default)]
    pub scopes: Scopes,
    /// The token stops working at this time; it must lie in the future.
    #[serde(default)]
    pub expires_at: Option<Timestamp>,
    /// Restrict the token to these repositories (at least one, at most [`TOKEN_REPOSITORIES_MAX`]); each
    /// must exist and be readable by the token's owner. Duplicates are removed.
    #[serde(default)]
    pub repositories: Option<Vec<RepoId>>,
    /// The token may only read, whatever its scopes say.
    #[serde(default)]
    pub read_only: bool,
}

/// Filter of [`list_tokens`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct TokenQuery {
    /// Whose tokens: by default the acting user's.
    #[serde(default)]
    pub user: Option<UserRef>,
}

/// Creates an access token and returns it with its value, shown only here.
///
/// Users create their own tokens; administrators and `System` anyone's. A token actor needs `write:user`
/// (so never a read-only token), and cannot give a token scopes it lacks, a wider repository
/// restriction than its own, or none when it is restricted.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `user` (`required`), `name`
/// (`required`, `too_long`, `invalid`), `scopes` (`required`), `expires_at` (`in_the_past`),
/// `repositories` (`required`, `too_long`, `unknown_repository`: a repository that does not exist or that
/// the token's owner may not read, not told apart); `Conflict` with [`codes::NAME_TAKEN`].
pub async fn create_token(ctx: &Ctx, actor: &Actor, input: CreateToken) -> Result<CreatedToken, Error> {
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

    let name = input.name.trim();
    let now = ctx.now();
    let mut v = Validation::new();
    v.check("name", check_name(name));
    if input.scopes.is_empty() {
        v.check("scopes", Err(codes::REQUIRED));
    }
    if input.expires_at.is_some_and(|at| at <= now) {
        v.check("expires_at", Err(codes::IN_THE_PAST));
    }
    let mut repositories = input.repositories;
    if let Some(list) = &mut repositories {
        list.sort_unstable();
        list.dedup();
        if list.is_empty() {
            v.check("repositories", Err(codes::REQUIRED));
        } else if list.len() > TOKEN_REPOSITORIES_MAX {
            v.check("repositories", Err(codes::TOO_LONG));
        }
    }
    v.finish()?;
    policy::may_grant(actor, input.scopes, repositories.as_deref())?;

    let mut uow = ctx.write(actor).await?;
    if let Some(list) = &repositories {
        repos::check_readable_by(
            &mut uow,
            UserActor::new(owner.id, owner.is_admin),
            list,
            ctx.instance().require_sign_in,
        )
        .await
        .map_err(|_| Error::invalid("repositories", codes::UNKNOWN_REPOSITORY))?;
    }
    let created = insert_token(
        &mut uow,
        NewTokenInput {
            owner: owner.id,
            name,
            scopes: input.scopes,
            read_only: input.read_only,
            expires_at: input.expires_at,
            repositories,
            oauth_grant: None,
            audience: None,
        },
    )
    .await?;
    uow.commit().await?;
    tracing::debug!(token = %created.token.id, user = %owner.id, "access token created");
    Ok(created)
}

/// A validated new token: [`create_token`] and the bootstrap of the first administrator insert it.
pub(crate) struct NewTokenInput<'a> {
    /// The owner, an active user.
    pub(crate) owner: UserId,
    /// The name, valid and trimmed.
    pub(crate) name: &'a str,
    /// The scopes, not empty.
    pub(crate) scopes: Scopes,
    /// Read only.
    pub(crate) read_only: bool,
    /// The expiry, in the future.
    pub(crate) expires_at: Option<Timestamp>,
    /// The repository restriction, sorted, without duplicates, not empty.
    pub(crate) repositories: Option<Vec<RepoId>>,
    /// The OAuth grant the token is issued under. The token is then named after the grant and its own
    /// lookup prefix, so the name is unique without a check by the caller; `name` is ignored.
    pub(crate) oauth_grant: Option<GrantId>,
    /// The resource the token is bound to (canonical URL, RFC 8707); `None`: valid at every interface.
    pub(crate) audience: Option<&'a str>,
}

/// Generates the value of a validated token and inserts the token inside a command's transaction.
///
/// Errors: `Conflict` with [`codes::NAME_TAKEN`].
pub(crate) async fn insert_token(
    uow: &mut UnitOfWork,
    new: NewTokenInput<'_>,
) -> Result<CreatedToken, Error> {
    let secret = TokenSecret::generate()?;
    let hash = hash_value(secret.expose());
    let prefix = lookup_prefix(secret.expose()).to_owned();
    let name = match new.oauth_grant {
        Some(grant) => format!("oauth:{grant}:{prefix}"),
        None => new.name.to_owned(),
    };
    let name = name.as_str();
    let lower_name = name.to_lowercase();
    let scopes_text = new.scopes.to_string();

    if new.oauth_grant.is_none() && store::name_taken(uow.tx(), new.owner, &lower_name).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewToken {
            user_id: new.owner,
            name,
            lower_name: &lower_name,
            prefix: &prefix,
            token_hash: &hash,
            scopes: &scopes_text,
            read_only: new.read_only,
            restricted: new.repositories.is_some(),
            expires_at: new.expires_at,
            now,
            oauth_grant_id: new.oauth_grant,
            audience: new.audience,
        },
    )
    .await?;
    if let Some(list) = &new.repositories {
        store::insert_repositories(uow.tx(), id, list).await?;
    }
    if new.oauth_grant.is_none() {
        // Tokens of OAuth grants are covered by the grant.
        uow.audit(
            NewEntry::new(kinds::TOKEN_CREATED)
                .subject(new.owner)
                .detail("token_id", id.get())
                .detail("name", name)
                .detail("scopes", scopes_text.clone())
                .detail("read_only", new.read_only),
        );
    }
    Ok(CreatedToken {
        token: TokenInfo {
            id,
            user: new.owner,
            name: name.to_owned(),
            prefix: display_prefix(&prefix),
            scopes: new.scopes,
            read_only: new.read_only,
            repositories: new.repositories,
            expires_at: new.expires_at,
            created_at: now,
            last_used_at: None,
        },
        secret,
    })
}

/// Lists a user's tokens (no values), oldest first, one page at a time. Users list their own tokens;
/// administrators and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user); `Invalid` on `cursor`, `user`
/// (`required` for `System` without one).
pub async fn list_tokens(
    ctx: &Ctx,
    actor: &Actor,
    query: TokenQuery,
    page: PageRequest,
) -> Result<Page<TokenInfo>, Error> {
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
        .map(|cursor| cursor.decode(TOKENS_LIST))
        .transpose()?;
    let limit = page.limit();

    let mut read = ctx.store().read().await?;
    let rows = store::list(
        &mut read,
        &ListTokens {
            user: owner,
            after: after.map(TokenId::new),
            limit: limit + 1,
        },
    )
    .await?;
    let shown: Vec<TokenId> = rows.iter().take(limit as usize).map(|row| row.id).collect();
    let restrictions = store::repositories_of(&mut read, &shown).await?;
    drop(read);

    let rows = rows
        .into_iter()
        .map(|row| {
            let repos: Vec<RepoId> = restrictions
                .iter()
                .filter(|(token, _)| *token == row.id)
                .map(|(_, repo)| *repo)
                .collect();
            let restricted = row.restricted.then_some(repos);
            Ok((row.id.get(), info_from_row(row, restricted)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |(key, _)| Cursor::encode(TOKENS_LIST, key),
        |(_, item)| item,
    ))
}

/// One token (no value). Visible to its owner, to administrators and to `System`; anyone else learns
/// `NotFound`.
///
/// Errors: `Unauthenticated`, `NotFound`.
pub async fn get_token(ctx: &Ctx, actor: &Actor, token: TokenId) -> Result<TokenInfo, Error> {
    policy::signed_in(actor)?;
    let mut read = ctx.store().read().await?;
    let row = store::get(&mut read, token).await?.ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id, Access::Read)?;
    let restricted = if row.restricted {
        Some(store::repositories(&mut read, token).await?)
    } else {
        None
    };
    drop(read);
    info_from_row(row, restricted)
}

/// Revokes a token: it stops working at once and is gone (its name can be used again). Users revoke
/// their own tokens (also the one they act through); administrators and `System` anyone's.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such token, or not the actor's to know).
pub async fn revoke_token(ctx: &Ctx, actor: &Actor, token: TokenId) -> Result<(), Error> {
    policy::signed_in(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get(uow.tx(), token).await?.ok_or(Error::NotFound)?;
    policy::access_existing(actor, row.user_id, Access::Write)?;
    store::delete(uow.tx(), token).await?;
    uow.audit(
        NewEntry::new(kinds::TOKEN_REVOKED)
            .subject(row.user_id)
            .detail("token_id", token.get()),
    );
    uow.commit().await?;
    tracing::debug!(token = %token, user = %row.user_id, "access token revoked");
    Ok(())
}

/// Resolves a presented token value to the actor it stands for: [`Actor::Token`] with the token's
/// owner, scopes, repository restriction and read-only flag. The actor asking does not matter.
///
/// An unknown, revoked or expired token, one of a disabled user, and a value of the wrong form are all
/// `Unauthenticated`, not told apart; only the lookup of the prefix differs in effort. The use is
/// recorded at most once a minute per token. The value is not logged.
///
/// A token issued for a resource (RFC 8707, see [`crate::oauth`]) is accepted only by that resource: this
/// function serves the instance itself (its base URL), so a token bound to the MCP endpoint is
/// `Unauthenticated` here. Tokens bound to no resource, and those made by hand, work everywhere.
///
/// Errors: `Unauthenticated`.
pub async fn authenticate_token(ctx: &Ctx, value: &str) -> Result<Actor, Error> {
    authenticate_token_for(ctx, value, &crate::oauth::issuer(&ctx.base_url())).await
}

/// Like [`authenticate_token`] for the interface that is the resource `audience` (a canonical resource
/// URL such as [`crate::oauth::mcp_resource`]): a token bound to another resource is `Unauthenticated`.
///
/// Errors: `Unauthenticated`.
pub async fn authenticate_token_for(ctx: &Ctx, value: &str, audience: &str) -> Result<Actor, Error> {
    // The token of a running Actions job (E22.6): read-only, one repository.
    if value.starts_with(crate::actions::tasks::JOB_TOKEN_PREFIX) {
        return crate::actions::tasks::authenticate_job_token(ctx, value).await;
    }
    if !well_formed(value) {
        return Err(Error::Unauthenticated);
    }
    let candidates = store::find_by_prefix(ctx.store().reader(), lookup_prefix(value)).await?;
    let hash = hash_value(value);
    // Every candidate is compared, in constant time, so the match is not revealed by where it is found.
    let mut found: Option<Candidate> = None;
    for candidate in candidates {
        if bool::from(candidate.token_hash.as_bytes().ct_eq(hash.as_bytes())) {
            found = Some(candidate);
        }
    }
    let Some(found) = found else {
        return Err(Error::Unauthenticated);
    };
    let now = ctx.now();
    let token = found.token;
    if token.expires_at.is_some_and(|at| at <= now) || found.owner_state != "active" {
        return Err(Error::Unauthenticated);
    }
    // Issued for another resource: that is a confused-deputy attempt, not a token of this one (RFC 8707).
    if found.audience.as_deref().is_some_and(|bound| bound != audience) {
        return Err(Error::Unauthenticated);
    }
    let scopes = parse_scopes(&token)?;
    let repos = store::repositories(ctx.store().reader(), token.id).await?;
    // A restricted token with no row left (its repositories are deleted) admits nothing.
    let repositories: Option<std::sync::Arc<[RepoId]>> = token.restricted.then(|| repos.into());

    let due = token
        .last_used_at
        .is_none_or(|last| now.as_unix_millis() - last.as_unix_millis() >= LAST_USED_GAP_MILLIS);
    if due {
        record_use(ctx, token.id, now).await;
    }
    Ok(Actor::Token(TokenActor::new(
        token.user_id,
        found.owner_is_admin,
        token.id,
        scopes,
        repositories,
        token.read_only,
    )))
}

/// The actor of the access token `id` (for the registry bearer tokens, which stand for a token that was
/// presented when they were made): `Unauthenticated` when it is gone, expired, or its owner is disabled.
pub(crate) async fn actor_for_token_id(ctx: &Ctx, id: TokenId) -> Result<Actor, Error> {
    let token = store::get(ctx.store().reader(), id)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if token.expires_at.is_some_and(|at| at <= ctx.now()) {
        return Err(Error::Unauthenticated);
    }
    let owner = cove_store::users::get(ctx.store().reader(), token.user_id)
        .await?
        .filter(|u| u.state == "active")
        .ok_or(Error::Unauthenticated)?;
    let scopes = parse_scopes(&token)?;
    let repos = store::repositories(ctx.store().reader(), token.id).await?;
    let repositories: Option<std::sync::Arc<[RepoId]>> = token.restricted.then(|| repos.into());
    Ok(Actor::Token(TokenActor::new(
        token.user_id,
        owner.is_admin,
        token.id,
        scopes,
        repositories,
        token.read_only,
    )))
}

/// The token a presented value stands for, whatever its state (expired or not): for revoking by value.
/// `None` for an unknown value or one of the wrong form. Compared in constant time, like
/// [`authenticate_token`].
pub(crate) async fn find_by_value(ctx: &Ctx, value: &str) -> Result<Option<TokenRow>, Error> {
    if !well_formed(value) {
        return Ok(None);
    }
    let candidates = store::find_by_prefix(ctx.store().reader(), lookup_prefix(value)).await?;
    let hash = hash_value(value);
    let mut found = None;
    for candidate in candidates {
        if bool::from(candidate.token_hash.as_bytes().ct_eq(hash.as_bytes())) {
            found = Some(candidate.token);
        }
    }
    Ok(found)
}

/// Lowercase hex SHA-256 of a secret value (for the other secrets of the OAuth flow, which have full
/// entropy too).
pub(crate) fn hash_secret(value: &str) -> String {
    hash_value(value)
}

/// Records a use. A failure is logged; the authentication still succeeds.
async fn record_use(ctx: &Ctx, token: TokenId, now: Timestamp) {
    let result = async {
        let mut tx = ctx.store().write().await?;
        store::touch(&mut tx, token, now, LAST_USED_GAP_MILLIS).await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(token = %token, %error, "could not record the use of an access token");
    }
}

fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err(codes::REQUIRED)
    } else if name.chars().count() > TOKEN_NAME_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if name.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// `cove_` and 40 base62 characters.
pub(crate) fn well_formed(value: &str) -> bool {
    value
        .strip_prefix(VALUE_PREFIX)
        .is_some_and(|rest| rest.len() == RANDOM_LEN && rest.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// The first 8 characters after `cove_` (the value is well formed).
fn lookup_prefix(value: &str) -> &str {
    &value[VALUE_PREFIX.len()..VALUE_PREFIX.len() + LOOKUP_LEN]
}

fn display_prefix(lookup: &str) -> String {
    format!("{VALUE_PREFIX}{lookup}")
}

/// Lowercase hex SHA-256 of the whole value.
fn hash_value(value: &str) -> String {
    use fmt::Write;
    let digest = Sha256::digest(value.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn parse_scopes(row: &TokenRow) -> Result<Scopes, Error> {
    Scopes::parse(&row.scopes).map_err(|error| {
        tracing::error!(token = %row.id, %error, "unknown scope in the database");
        Error::Internal
    })
}

fn info_from_row(row: TokenRow, repositories: Option<Vec<RepoId>>) -> Result<TokenInfo, Error> {
    Ok(TokenInfo {
        scopes: parse_scopes(&row)?,
        prefix: display_prefix(&row.prefix),
        id: row.id,
        user: row.user_id,
        name: row.name,
        read_only: row.read_only,
        repositories,
        expires_at: row.expires_at,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
    })
}

async fn load_user(ctx: &Ctx, user: &UserRef) -> Result<cove_store::users::UserRow, Error> {
    let reader = ctx.store().reader();
    let row = match user {
        UserRef::Id(id) => user_store::get(reader, *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(reader, &name.to_lowercase()).await?,
    };
    row.ok_or(Error::NotFound)
}
