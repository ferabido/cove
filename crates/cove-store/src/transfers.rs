//! Pending repository transfers (migration `0011_organizations.sql`, `repository_transfers`): a repository
//! waiting for its new owner to accept it. At most one per repository.
//!
//! Rules (who may start, accept, decline or cancel; what happens on acceptance) live in
//! `cove_core::repos::transfer`; this module only stores and finds rows.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::grants::push_org_owner;
use crate::ids::{RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`TransferRow`] for `FROM repository_transfers t JOIN repositories r JOIN users o
/// (owner) JOIN users d (doer) JOIN users n (recipient)`.
macro_rules! transfer_columns {
    () => {
        "t.repository_id, r.name AS repository_name, r.description AS repository_description, \
         r.owner_id, o.name AS owner_name, t.doer_id, d.name AS doer_name, t.recipient_id, \
         n.name AS recipient_name, n.kind AS recipient_kind, t.created_at"
    };
}

/// The joins of [`transfer_columns!`].
macro_rules! transfer_joins {
    () => {
        " FROM repository_transfers t JOIN repositories r ON r.id = t.repository_id \
         JOIN users o ON o.id = r.owner_id JOIN users d ON d.id = t.doer_id \
         JOIN users n ON n.id = t.recipient_id"
    };
}

/// A pending transfer as stored, with the names it involves.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TransferRow {
    /// The repository.
    pub repository_id: RepoId,
    /// Its current name.
    pub repository_name: String,
    /// Its description.
    pub repository_description: String,
    /// Its current owner.
    pub owner_id: UserId,
    /// The current owner's name.
    pub owner_name: String,
    /// The user who started the transfer.
    pub doer_id: UserId,
    /// Their name.
    pub doer_name: String,
    /// The new owner.
    pub recipient_id: UserId,
    /// The new owner's name.
    pub recipient_name: String,
    /// The new owner's kind: `user` or `organization`.
    pub recipient_kind: String,
    /// When the transfer was started.
    pub created_at: Timestamp,
}

/// Records a pending transfer of `repository` to `recipient`, started by `doer`. One pending already is
/// [`StoreError::Conflict`].
pub async fn insert(
    tx: &mut WriteTx,
    repository: RepoId,
    doer: UserId,
    recipient: UserId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repository_transfers (repository_id, doer_id, recipient_id, created_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(repository)
    .bind(doer)
    .bind(recipient)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The pending transfer of `repository`.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repository: RepoId,
) -> Result<Option<TransferRow>, StoreError> {
    let row = sqlx::query_as(concat!(
        "SELECT ",
        transfer_columns!(),
        transfer_joins!(),
        " WHERE t.repository_id = $1"
    ))
    .bind(repository)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Deletes the pending transfer of `repository`. Returns whether there was one.
pub async fn delete(tx: &mut WriteTx, repository: RepoId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM repository_transfers WHERE repository_id = $1")
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The filter and position of [`incoming`].
#[derive(Clone, Copy, Debug)]
pub struct IncomingTransfers {
    /// Transfers to this user, or to an organization they own.
    pub user: UserId,
    /// Only transfers after this `(creation time, repository id)` (the cursor).
    pub after: Option<(Timestamp, RepoId)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The pending transfers `filter.user` may accept: to themselves or to an organization they own, oldest
/// first, then by repository id.
pub async fn incoming<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &IncomingTransfers,
) -> Result<Vec<TransferRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(concat!(
        "SELECT ",
        transfer_columns!(),
        transfer_joins!(),
        " WHERE (t.recipient_id = "
    ));
    query.push_bind(filter.user).push(" OR");
    push_org_owner(&mut query, "t.recipient_id", filter.user);
    query.push(")");
    if let Some((time, id)) = filter.after {
        query
            .push(" AND (t.created_at, t.repository_id) > (")
            .push_bind(time)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    query
        .push(" ORDER BY t.created_at, t.repository_id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
