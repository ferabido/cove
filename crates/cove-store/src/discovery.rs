//! Discovery queries (migrations `0010_discovery.sql`, `0011_organizations.sql`): sorted, keyset-paginated
//! searches over repositories, users and organizations by a text that may occur in the name or
//! description.
//!
//! Which rows an actor may see is decided in `cove-core` and passed in (`Visible`, `only`, the flag for
//! disabled users); this module only turns it into SQL. The text is matched as a substring, without regard
//! to case for ASCII (SQLite `LIKE`); the caller lowercases it. A page starts after a `(key, id)` and is
//! ordered by `(key, id)`, ascending or descending, so it is stable while rows change.

use sqlx::QueryBuilder;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::{RepoId, UserId};
use crate::orgs::{OrgRow, OrgsVisible, push_org_visibility, select_orgs};
use crate::repos::{RepoWithGrants, Visible, push_visibility, select_with_grants};
use crate::time::Timestamp;
use crate::users::{USER_COLUMNS, UserRow, like_contains};
use sqlx::Executor;

/// What a search is ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    /// The lowercase name.
    Name,
    /// The time of the last change.
    Updated,
    /// The creation time.
    Created,
    /// The star count (repositories only; users and organizations have none, `cove-core` refuses it).
    Stars,
}

/// The sort key of a row, for the position after which a page starts. Its variant belongs to the sort
/// (`Text` for [`Sort::Name`], `Time` for the others).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key<'a> {
    /// A lowercase name.
    Text(&'a str),
    /// A time.
    Time(Timestamp),
    /// A count.
    Count(i64),
}

/// The position after which a page starts: the key and id of the last row of the previous page.
pub type After<'a> = (Key<'a>, i64);

/// The filter, order and position of [`search_repos`].
#[derive(Clone, Copy, Debug)]
pub struct SearchRepos<'a> {
    /// The repositories the actor may see.
    pub visible: Visible,
    /// Only these repositories (a token's restriction).
    pub only: Option<&'a [RepoId]>,
    /// The user whose grants are read with each row (see [`RepoWithGrants`]).
    pub viewer: Option<UserId>,
    /// Only repositories of the owner (user or organization) with this lowercase name.
    pub owner_lower_name: Option<&'a str>,
    /// Only repositories of this visibility (`public`, `internal` or `private`).
    pub visibility: Option<&'a str>,
    /// Only repositories whose name or description contains this lowercase text.
    pub text: Option<&'a str>,
    /// Only repositories with this topic.
    pub topic: Option<&'a str>,
    /// The order.
    pub sort: Sort,
    /// Largest key first.
    pub descending: bool,
    /// Only rows after this position in the order.
    pub after: Option<After<'a>>,
    /// At most this many rows.
    pub limit: u32,
}

fn column(sort: Sort, name: &'static str, updated: &'static str, created: &'static str) -> &'static str {
    match sort {
        Sort::Name => name,
        Sort::Updated => updated,
        Sort::Created => created,
        // Only repositories have stars; the other searches never get here.
        Sort::Stars => name,
    }
}

fn push_order_and_position(
    query: &mut QueryBuilder<Sqlite>,
    key_column: &str,
    id_column: &str,
    descending: bool,
    after: Option<After<'_>>,
    limit: u32,
) {
    if let Some((key, id)) = after {
        query.push(format!(
            " AND ({key_column}, {id_column}) {} (",
            if descending { "<" } else { ">" }
        ));
        match key {
            Key::Text(text) => query.push_bind(text.to_owned()),
            Key::Time(time) => query.push_bind(time),
            Key::Count(count) => query.push_bind(count),
        };
        query.push(", ").push_bind(id).push(")");
    }
    let direction = if descending { "DESC" } else { "ASC" };
    query
        .push(format!(
            " ORDER BY {key_column} {direction}, {id_column} {direction} LIMIT "
        ))
        .push_bind(i64::from(limit));
}

/// Repositories whose name or description contains the text, in the asked order, each with the grants
/// of `filter.viewer`. One query.
pub async fn search_repos<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &SearchRepos<'_>,
) -> Result<Vec<RepoWithGrants>, StoreError> {
    let mut query = select_with_grants(filter.viewer);
    push_visibility(&mut query, filter.visible, filter.only);
    if let Some(owner) = filter.owner_lower_name {
        query.push(" AND u.lower_name = ").push_bind(owner);
    }
    if let Some(visibility) = filter.visibility {
        query.push(" AND r.visibility = ").push_bind(visibility);
    }
    if let Some(topic) = filter.topic {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM repository_topics t WHERE t.repository_id = r.id AND t.topic = ",
            )
            .push_bind(topic.to_owned())
            .push(")");
    }
    if let Some(text) = filter.text {
        let pattern = like_contains(text);
        query
            .push(" AND (r.lower_name LIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR r.description LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
    }
    let key = if filter.sort == Sort::Stars {
        "r.star_count"
    } else {
        column(filter.sort, "r.lower_name", "r.updated_at", "r.created_at")
    };
    push_order_and_position(
        &mut query,
        key,
        "r.id",
        filter.descending,
        filter.after,
        filter.limit,
    );
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The filter, order and position of [`search_users`].
#[derive(Clone, Copy, Debug)]
pub struct SearchUsers<'a> {
    /// Only users whose name or display name (or, with `match_email`, e-mail address) contains this
    /// lowercase text.
    pub text: Option<&'a str>,
    /// Match the e-mail address too.
    pub match_email: bool,
    /// Include disabled users.
    pub include_disabled: bool,
    /// The order.
    pub sort: Sort,
    /// Largest key first.
    pub descending: bool,
    /// Only rows after this position in the order.
    pub after: Option<After<'a>>,
    /// At most this many rows.
    pub limit: u32,
}

/// Users whose name, display name or (when asked) e-mail address contains the text, in the asked order.
/// One query.
pub async fn search_users<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &SearchUsers<'_>,
) -> Result<Vec<UserRow>, StoreError> {
    let mut query =
        QueryBuilder::<Sqlite>::new(format!("SELECT {USER_COLUMNS} FROM users WHERE kind = 'user'"));
    if !filter.include_disabled {
        query.push(" AND state = 'active'");
    }
    if let Some(text) = filter.text {
        let pattern = like_contains(text);
        query
            .push(" AND (lower_name LIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR display_name LIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\'");
        if filter.match_email {
            query
                .push(" OR lower_email LIKE ")
                .push_bind(pattern)
                .push(" ESCAPE '\\'");
        }
        query.push(")");
    }
    let key = column(filter.sort, "lower_name", "updated_at", "created_at");
    push_order_and_position(
        &mut query,
        key,
        "id",
        filter.descending,
        filter.after,
        filter.limit,
    );
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The filter, order and position of [`search_orgs`].
#[derive(Clone, Copy, Debug)]
pub struct SearchOrgs<'a> {
    /// The organizations the actor may see.
    pub visible: OrgsVisible,
    /// The user whose ownership and membership are read with each row.
    pub viewer: Option<UserId>,
    /// Only organizations whose name or display name contains this lowercase text.
    pub text: Option<&'a str>,
    /// The order.
    pub sort: Sort,
    /// Largest key first.
    pub descending: bool,
    /// Only rows after this position in the order.
    pub after: Option<After<'a>>,
    /// At most this many rows.
    pub limit: u32,
}

/// Organizations whose name or display name contains the text, in the asked order. One query.
pub async fn search_orgs<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &SearchOrgs<'_>,
) -> Result<Vec<OrgRow>, StoreError> {
    let mut query = select_orgs(filter.viewer);
    push_org_visibility(&mut query, filter.visible);
    if let Some(text) = filter.text {
        let pattern = like_contains(text);
        query
            .push(" AND (u.lower_name LIKE ")
            .push_bind(pattern.clone())
            .push(" ESCAPE '\\' OR u.display_name LIKE ")
            .push_bind(pattern)
            .push(" ESCAPE '\\')");
    }
    let key = column(filter.sort, "u.lower_name", "u.updated_at", "u.created_at");
    push_order_and_position(
        &mut query,
        key,
        "u.id",
        filter.descending,
        filter.after,
        filter.limit,
    );
    Ok(query.build_query_as().fetch_all(executor).await?)
}
