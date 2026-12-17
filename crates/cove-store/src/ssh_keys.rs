//! The `ssh_keys` table (migration `0035_ssh_keys.sql`): SSH public keys of users (and, with E05.7, deploy
//! keys of repositories).
//!
//! Rules (parsing, validation, who may do what) live in `cove_core::ssh_keys`; this module only stores and
//! finds rows. The unique index on the fingerprint makes a key unique across the whole instance.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{RepoId, SshKeyId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

const COLUMNS: &str = "id, kind, user_id, repository_id, read_only, created_by, title, key_type, bits, \
     fingerprint, public_key, created_at, last_used_at";

/// A key as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SshKeyRow {
    /// The id.
    pub id: SshKeyId,
    /// `user` or `deploy`.
    pub kind: String,
    /// The owner of a user key; `None` for a deploy key.
    pub user_id: Option<UserId>,
    /// The repository of a deploy key; `None` for a user key.
    pub repository_id: Option<RepoId>,
    /// Whether a deploy key only reads (always true for user keys, where it means nothing).
    #[sqlx(try_from = "Flag")]
    pub read_only: bool,
    /// Who added a deploy key; `None` for user keys and after that account was deleted.
    pub created_by: Option<UserId>,
    /// The title.
    pub title: String,
    /// The key type as OpenSSH names it (`ssh-ed25519`).
    pub key_type: String,
    /// The size in bits.
    pub bits: i64,
    /// The SHA-256 fingerprint (`SHA256:...`).
    pub fingerprint: String,
    /// The canonical `<type> <base64>` text.
    pub public_key: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// When it was last used (at minute resolution); `None` never.
    pub last_used_at: Option<Timestamp>,
}

/// A user key to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewUserKey<'a> {
    /// The owner.
    pub user_id: UserId,
    /// The title.
    pub title: &'a str,
    /// The key type.
    pub key_type: &'a str,
    /// The size in bits.
    pub bits: i64,
    /// The fingerprint.
    pub fingerprint: &'a str,
    /// The canonical key text.
    pub public_key: &'a str,
    /// Creation time.
    pub now: Timestamp,
    /// The authentication source the key comes from (migration 0058), `None` for a key a person added.
    pub auth_source_id: Option<i64>,
}

/// Inserts a user key and returns its id. A key that exists already (a user key or a deploy key) is
/// [`StoreError::Conflict`].
pub async fn insert_user_key(tx: &mut WriteTx, key: &NewUserKey<'_>) -> Result<SshKeyId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO ssh_keys (kind, user_id, title, key_type, bits, fingerprint, public_key, created_at, \
         auth_source_id) VALUES ('user', $1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(key.user_id)
    .bind(key.title)
    .bind(key.key_type)
    .bind(key.bits)
    .bind(key.fingerprint)
    .bind(key.public_key)
    .bind(key.now)
    .bind(key.auth_source_id)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The keys of a user that come from an authentication source: id, fingerprint and canonical text.
pub async fn list_of_user_and_source<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
    source: i64,
) -> Result<Vec<(SshKeyId, String, String)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, fingerprint, public_key FROM ssh_keys \
         WHERE kind = 'user' AND user_id = $1 AND auth_source_id = $2 ORDER BY id LIMIT 1000",
    )
    .bind(user)
    .bind(source)
    .fetch_all(executor)
    .await?)
}

/// Whether any key (of a user or a repository) has this fingerprint.
pub async fn fingerprint_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    fingerprint: &str,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ssh_keys WHERE fingerprint = $1)")
        .bind(fingerprint)
        .fetch_one(executor)
        .await?;
    Ok(taken)
}

/// The key with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: SshKeyId,
) -> Result<Option<SshKeyRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, kind, user_id, repository_id, read_only, created_by, title, key_type, bits, fingerprint, \
         public_key, created_at, last_used_at FROM ssh_keys WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The number of keys of a user.
pub async fn count_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    user: UserId,
) -> Result<i64, StoreError> {
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM ssh_keys WHERE kind = 'user' AND user_id = $1")
        .bind(user)
        .fetch_one(executor)
        .await?;
    Ok(count)
}

/// Deletes a key. Returns whether it existed.
pub async fn delete(tx: &mut WriteTx, id: SshKeyId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM ssh_keys WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// What [`list_of_user`] asks for.
#[derive(Clone, Copy, Debug)]
pub struct ListKeys {
    /// Whose keys.
    pub user: UserId,
    /// Only keys after this id.
    pub after: Option<SshKeyId>,
    /// At most this many.
    pub limit: u32,
}

/// A user's keys ordered by id.
pub async fn list_of_user<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListKeys,
) -> Result<Vec<SshKeyRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Db>::new(format!(
        "SELECT {COLUMNS} FROM ssh_keys WHERE kind = 'user' AND user_id = "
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

/// A user key found by its fingerprint, with the state of its owner.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UserKeyCandidate {
    /// The key.
    #[sqlx(flatten)]
    pub key: SshKeyRow,
    /// Whether the owner is an administrator now.
    #[sqlx(try_from = "Flag")]
    pub owner_is_admin: bool,
    /// The owner's state now (`active` or `disabled`).
    pub owner_state: String,
}

/// The user key with this fingerprint, with its owner. Deploy keys are not found here.
pub async fn find_user_key<'e>(
    executor: impl Executor<'e, Database = Db>,
    fingerprint: &str,
) -> Result<Option<UserKeyCandidate>, StoreError> {
    let row = sqlx::query_as(
        "SELECT k.id, k.kind, k.user_id, k.repository_id, k.read_only, k.created_by, k.title, k.key_type, \
         k.bits, k.fingerprint, k.public_key, k.created_at, k.last_used_at, u.is_admin AS owner_is_admin, u.state AS owner_state \
         FROM ssh_keys k JOIN users u ON u.id = k.user_id \
         WHERE k.fingerprint = $1 AND k.kind = 'user' AND u.kind = 'user'",
    )
    .bind(fingerprint)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Records a use at `now` unless the last recorded use is less than `min_gap_millis` ago. Returns whether
/// a row changed.
pub async fn touch(
    tx: &mut WriteTx,
    id: SshKeyId,
    now: Timestamp,
    min_gap_millis: i64,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "UPDATE ssh_keys SET last_used_at = $2 \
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

/// A deploy key to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewDeployKey<'a> {
    /// The repository.
    pub repository_id: RepoId,
    /// Who adds it.
    pub created_by: Option<UserId>,
    /// Whether it only reads.
    pub read_only: bool,
    /// The title.
    pub title: &'a str,
    /// The key type.
    pub key_type: &'a str,
    /// The size in bits.
    pub bits: i64,
    /// The fingerprint.
    pub fingerprint: &'a str,
    /// The canonical key text.
    pub public_key: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a deploy key and returns its id. A key that exists already (a user key or a deploy key) is
/// [`StoreError::Conflict`].
pub async fn insert_deploy_key(tx: &mut WriteTx, key: &NewDeployKey<'_>) -> Result<SshKeyId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO ssh_keys (kind, repository_id, created_by, read_only, title, key_type, bits, fingerprint, \
         public_key, created_at) VALUES ('deploy', $1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
    )
    .bind(key.repository_id)
    .bind(key.created_by)
    .bind(flag(key.read_only))
    .bind(key.title)
    .bind(key.key_type)
    .bind(key.bits)
    .bind(key.fingerprint)
    .bind(key.public_key)
    .bind(key.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The number of deploy keys of a repository.
pub async fn count_of_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    repository: RepoId,
) -> Result<i64, StoreError> {
    let count =
        sqlx::query_scalar("SELECT COUNT(*) FROM ssh_keys WHERE kind = 'deploy' AND repository_id = $1")
            .bind(repository)
            .fetch_one(executor)
            .await?;
    Ok(count)
}

/// What [`list_of_repository`] asks for.
#[derive(Clone, Copy, Debug)]
pub struct ListDeployKeys {
    /// Whose keys.
    pub repository: RepoId,
    /// Only keys after this id.
    pub after: Option<SshKeyId>,
    /// At most this many.
    pub limit: u32,
}

/// A repository's deploy keys ordered by id.
pub async fn list_of_repository<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListDeployKeys,
) -> Result<Vec<SshKeyRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Db>::new(format!(
        "SELECT {COLUMNS} FROM ssh_keys WHERE kind = 'deploy' AND repository_id = "
    ));
    query.push_bind(filter.repository);
    if let Some(after) = filter.after {
        query.push(" AND id > ").push_bind(after);
    }
    query
        .push(" ORDER BY id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The deploy key with this fingerprint.
pub async fn find_deploy_key<'e>(
    executor: impl Executor<'e, Database = Db>,
    fingerprint: &str,
) -> Result<Option<SshKeyRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, kind, user_id, repository_id, read_only, created_by, title, key_type, bits, fingerprint, \
         public_key, created_at, last_used_at FROM ssh_keys WHERE kind = 'deploy' AND fingerprint = $1",
    )
    .bind(fingerprint)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}
