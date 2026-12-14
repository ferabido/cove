//! Reactions on issues and comments (migration `0039_issue_reactions.sql`).
//!
//! Rules (the set of reactions, who may react) live in `cove-core`; this module stores and counts. A
//! target is the issue itself (`None`) or one of its comments (`Some(comment)`).

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{CommentId, IssueId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The number of one reaction on one target.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CountRow {
    /// The comment; `None`: the issue itself.
    pub comment_id: Option<CommentId>,
    /// The reaction.
    pub reaction: String,
    /// How many users reacted so.
    pub count: i64,
}

/// A user who reacted.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ReactionUserRow {
    /// The comment; `None`: the issue itself.
    pub comment_id: Option<CommentId>,
    /// The reaction.
    pub reaction: String,
    /// The user.
    pub user_id: UserId,
    /// The user's name.
    pub name: String,
    /// The user's display name.
    pub display_name: String,
}

/// Adds a reaction; `false` when the user had reacted so already.
pub async fn insert(
    tx: &mut WriteTx,
    issue: IssueId,
    comment: Option<CommentId>,
    user: UserId,
    reaction: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let sql = if comment.is_some() {
        "INSERT INTO issue_reactions (issue_id, comment_id, user_id, reaction, created_at) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (comment_id, user_id, reaction) \
         WHERE comment_id IS NOT NULL DO NOTHING"
    } else {
        "INSERT INTO issue_reactions (issue_id, comment_id, user_id, reaction, created_at) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (issue_id, user_id, reaction) \
         WHERE comment_id IS NULL DO NOTHING"
    };
    let done = sqlx::query(sql)
        .bind(issue)
        .bind(comment)
        .bind(user)
        .bind(reaction)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Takes a reaction back; `false` when the user had not reacted so.
pub async fn delete(
    tx: &mut WriteTx,
    issue: IssueId,
    comment: Option<CommentId>,
    user: UserId,
    reaction: &str,
) -> Result<bool, StoreError> {
    let done = match comment {
        Some(comment) => {
            sqlx::query(
                "DELETE FROM issue_reactions WHERE issue_id = $1 AND comment_id = $2 AND user_id = $3 \
                 AND reaction = $4",
            )
            .bind(issue)
            .bind(comment)
            .bind(user)
            .bind(reaction)
            .execute(tx)
            .await?
        }
        None => {
            sqlx::query(
                "DELETE FROM issue_reactions WHERE issue_id = $1 AND comment_id IS NULL AND user_id = $2 \
                 AND reaction = $3",
            )
            .bind(issue)
            .bind(user)
            .bind(reaction)
            .execute(tx)
            .await?
        }
    };
    Ok(done.rows_affected() > 0)
}

/// Pushes ` AND (r.comment_id IS NULL OR r.comment_id IN (...))` for the wanted targets.
fn push_targets(query: &mut QueryBuilder<Sqlite>, targets: &[Option<CommentId>]) {
    query.push(" AND (");
    let mut first = true;
    if targets.iter().any(Option::is_none) {
        query.push("r.comment_id IS NULL");
        first = false;
    }
    let comments: Vec<CommentId> = targets.iter().flatten().copied().collect();
    if !comments.is_empty() {
        if !first {
            query.push(" OR ");
        }
        query.push("r.comment_id IN (");
        let mut separated = query.separated(", ");
        for comment in comments {
            separated.push_bind(comment);
        }
        query.push(")");
        first = false;
    }
    if first {
        query.push("0 = 1");
    }
    query.push(")");
}

/// The number of every reaction on each of `targets` of the issue (rows only for reactions that exist).
pub async fn counts<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    targets: &[Option<CommentId>],
) -> Result<Vec<CountRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT r.comment_id, r.reaction, COUNT(*) AS count FROM issue_reactions r WHERE r.issue_id = ",
    );
    query.push_bind(issue);
    push_targets(&mut query, targets);
    query.push(" GROUP BY r.comment_id, r.reaction");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The first `per_group` users (by time) of every reaction on each of `targets`.
pub async fn users<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    targets: &[Option<CommentId>],
    per_group: u32,
) -> Result<Vec<ReactionUserRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT x.comment_id, x.reaction, x.user_id, x.name, x.display_name FROM ( \
           SELECT r.comment_id, r.reaction, r.user_id, u.name, u.display_name, r.created_at, r.id, \
                  ROW_NUMBER() OVER (PARTITION BY r.comment_id, r.reaction ORDER BY r.created_at, r.id) AS n \
           FROM issue_reactions r JOIN users u ON u.id = r.user_id WHERE r.issue_id = ",
    );
    query.push_bind(issue);
    push_targets(&mut query, targets);
    query
        .push(") x WHERE x.n <= ")
        .push_bind(i64::from(per_group))
        .push(" ORDER BY x.created_at, x.id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// What `user` reacted with on each of `targets`: `(comment, reaction)`.
pub async fn of_user<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    issue: IssueId,
    targets: &[Option<CommentId>],
    user: UserId,
) -> Result<Vec<(Option<CommentId>, String)>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT r.comment_id, r.reaction FROM issue_reactions r WHERE r.issue_id = ",
    );
    query.push_bind(issue);
    query.push(" AND r.user_id = ").push_bind(user);
    push_targets(&mut query, targets);
    Ok(query.build_query_as().fetch_all(executor).await?)
}
