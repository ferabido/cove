//! The `access_tokens` and `access_token_repositories` tables (migration `0003_access_tokens.sql`).
//!
//! Rules (formats, scopes, permissions) live in `cove-core`; this module only stores and finds rows. The
//! token value is never seen here: only its hash and lookup prefix.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{GrantId, RepoId, TokenId, UserId};
use crate::repos::RepoGrants;
use crate::store::WriteTx;
use crate::time::Timestamp;

const TOKEN_COLUMNS: &str =
    "id, user_id, name, prefix, scopes, read_only, restricted, expires_at, created_at, last_used_at";

/// A token as stored, without its hash.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TokenRow {
    /// The id.
    pub id: TokenId,
    /// The owner.
    pub user_id: UserId,
    /// The name as given.
    pub name: String,
    /// The lookup prefix of the value.
    pub prefix: String,
    /// The scopes in their text form.
    pub scopes: String,
    /// Whether the token may only read.
    #[sqlx(try_from = "Flag")]
    pub read_only: bool,
    /// Whether the token is restricted to the repositories of `access_token_repositories`. A restricted
    /// token with no row left admits no repository.
    #[sqlx(try_from = "Flag")]
    pub restricted: bool,
    /// When it expires; `None` never.
    pub expires_at: Option<Timestamp>,
    /// Creation time.
    pub created_at: Timestamp,
    /// When it was last used (at minute resolution); `None` never.
    pub last_used_at: Option<Timestamp>,
}

/// A token to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewToken<'a> {
    /// The owner.
    pub user_id: UserId,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The lookup prefix of the value.
    pub prefix: &'a str,
    /// The lowercase hex SHA-256 of the value.
    pub token_hash: &'a str,
    /// The scopes in their text form.
    pub scopes: &'a str,
    /// Whether the token may only read.
    pub read_only: bool,
    /// Whether the token is restricted to repositories (inserted with [`insert_repositories`]).
    pub restricted: bool,
    /// When it expires.
    pub expires_at: Option<Timestamp>,
    /// Creation time.
    pub now: Timestamp,
    /// The OAuth grant the token was issued under; `None` for a token made by hand.
    pub oauth_grant_id: Option<GrantId>,
    /// The resource the token is bound to (canonical URL); `None`: valid at every interface.
    pub audience: Option<&'a str>,
}

/// Inserts a token and returns its id. A name the user already uses is [`StoreError::Conflict`]; check
/// with [`name_taken`] first to answer precisely.
pub async fn insert(tx: &mut WriteTx, token: &NewToken<'_>) -> Result<TokenId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO access_tokens (user_id, name, lower_name, prefix, token_hash, scopes, read_only, \
         restricted, expires_at, created_at, oauth_grant_id, audience) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING id",
    )
    .bind(token.user_id)
    .bind(token.name)
    .bind(token.lower_name)
    .bind(token.prefix)
    .bind(token.token_hash)
    .bind(token.scopes)
    .bind(flag(token.read_only))
    .bind(flag(token.restricted))
    .bind(token.expires_at)
    .bind(token.now)
    .bind(token.oauth_grant_id)
    .bind(token.audience)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Restricts a token to repositories (one statement).
pub async fn insert_repositories(
    tx: &mut WriteTx,
    token: TokenId,
    repositories: &[RepoId],
) -> Result<(), StoreError> {
    if repositories.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::<Db>::new("INSERT INTO access_token_repositories (token_id, repository_id) ");
    query.push_values(repositories, |mut row, repo| {
        row.push_bind(token).push_bind(*repo);
    });
    query.build().execute(tx).await?;
    Ok(())
}

/// Whether the user already has a token with this lowercase name.
pub async fn name_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    lower_name: &str,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM access_tokens WHERE user_id = $1 AND lower_name = $2)",
    )
    .bind(user)
    .bind(lower_name)
    .fetch_one(executor)
    .await?;
    Ok(taken)
}

/// The token with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: TokenId,
) -> Result<Option<TokenRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, user_id, name, prefix, scopes, read_only, restricted, expires_at, created_at, \
         last_used_at FROM access_tokens WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Deletes a token and its repository restriction. Returns whether it existed.
pub async fn delete(tx: &mut WriteTx, id: TokenId) -> Result<bool, StoreError> {
    // Explicit, so the restriction goes even where the cascade is not enforced.
    sqlx::query("DELETE FROM access_token_repositories WHERE token_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM access_tokens WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// A candidate of a lookup by prefix: the token with its hash and the state of its owner.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Candidate {
    /// The token.
    #[sqlx(flatten)]
    pub token: TokenRow,
    /// The lowercase hex SHA-256 of the value.
    pub token_hash: String,
    /// Whether the owner is an administrator.
    #[sqlx(try_from = "Flag")]
    pub owner_is_admin: bool,
    /// The owner's state (`active` or `disabled`).
    pub owner_state: String,
    /// The resource the token was issued for (the canonical URL); `None`: any interface.
    pub audience: Option<String>,
}

/// The tokens with this prefix, with their hash and owner (the caller compares the hash).
pub async fn find_by_prefix<'e>(
    executor: impl Executor<'e, Database = Db>,
    prefix: &str,
) -> Result<Vec<Candidate>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT t.id, t.user_id, t.name, t.prefix, t.scopes, t.read_only, t.restricted, t.expires_at, \
         t.created_at, t.last_used_at, t.token_hash, u.is_admin AS owner_is_admin, u.state AS owner_state, \
         t.audience \
         FROM access_tokens t JOIN users u ON u.id = t.user_id WHERE t.prefix = $1 LIMIT 20",
    )
    .bind(prefix)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The repository rows of a token, ordered. Whether the token is restricted is [`TokenRow::restricted`],
/// not whether rows exist.
pub async fn repositories<'e>(
    executor: impl Executor<'e, Database = Db>,
    token: TokenId,
) -> Result<Vec<RepoId>, StoreError> {
    let rows = sqlx::query_scalar(
        "SELECT repository_id FROM access_token_repositories WHERE token_id = $1 ORDER BY repository_id",
    )
    .bind(token)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Records a use at `now` unless the last recorded use is less than `min_gap_millis` ago. Returns
/// whether a row changed.
pub async fn touch(
    tx: &mut WriteTx,
    id: TokenId,
    now: Timestamp,
    min_gap_millis: i64,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE access_tokens SET last_used_at = $2 \
         WHERE id = $1 AND (last_used_at IS NULL OR last_used_at <= $3)",
    )
    .bind(id)
    .bind(now)
    .bind(Timestamp::from_unix_millis(
        now.as_unix_millis().saturating_sub(min_gap_millis),
    ))
    .execute(tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListTokens {
    /// Whose tokens.
    pub user: UserId,
    /// Only ids after this one (the cursor).
    pub after: Option<TokenId>,
    /// At most this many rows.
    pub limit: u32,
}

/// A user's tokens ordered by id.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListTokens,
) -> Result<Vec<TokenRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Db>::new(format!(
        "SELECT {TOKEN_COLUMNS} FROM access_tokens WHERE oauth_grant_id IS NULL AND user_id = "
    ));
    query.push_bind(filter.user);
    if let Some(after) = filter.after {
        query.push(" AND id > ").push_bind(after);
    }
    query
        .push(" ORDER BY id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The restrictions of several tokens at once: `(token, repository)` pairs.
pub async fn repositories_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    tokens: &[TokenId],
) -> Result<Vec<(TokenId, RepoId)>, StoreError> {
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT token_id, repository_id FROM access_token_repositories WHERE token_id IN (",
    );
    let mut list = query.separated(", ");
    for token in tokens {
        list.push_bind(*token);
    }
    query.push(") ORDER BY token_id, repository_id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// A user holding access tokens restricted to a repository (see [`restricted_to`]).
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RestrictedHolder {
    /// The user.
    pub user_id: UserId,
    /// Whether the user is an administrator.
    #[sqlx(try_from = "Flag")]
    pub is_admin: bool,
    /// How many of the user's tokens are restricted to the repository.
    pub tokens: i64,
    /// What the user holds on the repository besides owning it (their collaborator role, organization
    /// ownership and membership).
    #[sqlx(flatten)]
    pub grants: RepoGrants,
}

/// The active users with tokens restricted to `repository` that have not expired at `now`, ordered by
/// user id; at most `limit` users. For the preview of a visibility change: which of these tokens stop
/// working is decided by `cove-core`.
pub async fn restricted_to<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
    now: Timestamp,
    limit: u32,
) -> Result<Vec<RestrictedHolder>, StoreError> {
    let rows = sqlx::query_as(concat!(
        "SELECT t.user_id, u.is_admin, count(*) AS tokens, ",
        grant_columns!("$1", "p.owner_id", "t.user_id"),
        " FROM access_token_repositories a \
         JOIN access_tokens t ON t.id = a.token_id \
         JOIN users u ON u.id = t.user_id \
         JOIN repositories p ON p.id = a.repository_id \
         WHERE a.repository_id = $1 AND t.restricted = 1 AND u.state = 'active' \
         AND (t.expires_at IS NULL OR t.expires_at > $2) \
         GROUP BY t.user_id, u.is_admin, p.owner_id ORDER BY t.user_id LIMIT $3"
    ))
    .bind(repository)
    .bind(now)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}
