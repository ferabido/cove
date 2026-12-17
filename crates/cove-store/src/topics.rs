//! The `repository_topics` table (migration `0127_topics.sql`).

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::RepoId;
use crate::repos::{Visible, push_visibility};
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The topics of a repository, by name.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    repo: RepoId,
) -> Result<Vec<String>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT topic FROM repository_topics WHERE repository_id = $1 ORDER BY topic")
            .bind(repo)
            .fetch_all(executor)
            .await?,
    )
}

/// Replaces the topics of a repository.
pub async fn replace(
    tx: &mut WriteTx,
    repo: RepoId,
    topics: &[String],
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM repository_topics WHERE repository_id = $1")
        .bind(repo)
        .execute(&mut *tx)
        .await?;
    for topic in topics {
        sqlx::query("INSERT INTO repository_topics (repository_id, topic, created_at) VALUES ($1, $2, $3)")
            .bind(repo)
            .bind(topic)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// A topic and how many repositories the reader may see with it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct TopicRow {
    /// The topic.
    pub topic: String,
    /// How many visible repositories have it.
    pub repositories: i64,
}

/// What a search of topics asks for.
#[derive(Clone, Copy, Debug)]
pub struct Search<'a> {
    /// The repositories the reader may see.
    pub visible: Visible,
    /// A token's restriction.
    pub only: Option<&'a [RepoId]>,
    /// Only topics containing this lowercase text.
    pub text: Option<&'a str>,
    /// Only topics after this one (the cursor).
    pub after: Option<&'a str>,
    /// At most this many rows.
    pub limit: u32,
}

/// Topics of the repositories the reader may see, by name.
pub async fn search<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    search: &Search<'_>,
) -> Result<Vec<TopicRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT t.topic AS topic, COUNT(*) AS repositories FROM repository_topics t \
         JOIN repositories r ON r.id = t.repository_id JOIN users u ON u.id = r.owner_id WHERE 1 = 1",
    );
    push_visibility(&mut query, search.visible, search.only);
    if let Some(text) = search.text {
        query
            .push(" AND t.topic LIKE ")
            .push_bind(format!(
                "%{}%",
                text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
            ))
            .push(" ESCAPE '\\'");
    }
    if let Some(after) = search.after {
        query.push(" AND t.topic > ").push_bind(after.to_owned());
    }
    query
        .push(" GROUP BY t.topic ORDER BY t.topic LIMIT ")
        .push_bind(i64::from(search.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}
