//! The `users` table: user accounts (migration `0002_users.sql`).
//!
//! Rules (name forms, permissions, passwords) live in `cove-core`; this module only stores and finds rows.
//! Names and e-mail addresses are looked up by their lowercase form, which the caller computes.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`UserRow`], in its order.
const USER_COLUMNS: &str =
    "id, name, lower_name, email, lower_email, display_name, is_admin, state, created_at, updated_at";

/// A user as stored, without the password hash.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UserRow {
    /// The id.
    pub id: UserId,
    /// The name as given.
    pub name: String,
    /// The name in lowercase (unique).
    pub lower_name: String,
    /// The e-mail address as given.
    pub email: String,
    /// The e-mail address in lowercase (unique).
    pub lower_email: String,
    /// The display name, empty when not given.
    pub display_name: String,
    /// Administrator of the instance.
    pub is_admin: bool,
    /// `active` or `disabled`.
    pub state: String,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// A user to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewUser<'a> {
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The e-mail address as given.
    pub email: &'a str,
    /// The e-mail address in lowercase.
    pub lower_email: &'a str,
    /// The display name, empty when not given.
    pub display_name: &'a str,
    /// Administrator of the instance.
    pub is_admin: bool,
    /// `active` or `disabled`.
    pub state: &'a str,
    /// A PHC string, or `None` for no password.
    pub password_hash: Option<&'a str>,
    /// Creation time (also the first `updated_at`).
    pub now: Timestamp,
}

/// Inserts a user and returns its id. A taken name or e-mail address is [`StoreError::Conflict`]; check
/// with [`taken`] first to know which.
pub async fn insert(tx: &mut WriteTx, user: &NewUser<'_>) -> Result<UserId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO users (name, lower_name, email, lower_email, display_name, is_admin, state, \
         password_hash, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) RETURNING id",
    )
    .bind(user.name)
    .bind(user.lower_name)
    .bind(user.email)
    .bind(user.lower_email)
    .bind(user.display_name)
    .bind(user.is_admin)
    .bind(user.state)
    .bind(user.password_hash)
    .bind(user.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Which of a name and an e-mail address belong to users other than `except`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// A user other than `except` has the name.
    pub name: bool,
    /// A user other than `except` has the e-mail address.
    pub email: bool,
}

/// Whether `lower_name` or `lower_email` is used by a user other than `except`, in one query.
pub async fn taken<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    lower_name: &str,
    lower_email: &str,
    except: Option<UserId>,
) -> Result<Taken, StoreError> {
    // At most two rows: one user per unique key.
    let rows: Vec<(UserId, String, String)> = sqlx::query_as(
        "SELECT id, lower_name, lower_email FROM users \
         WHERE lower_name = $1 OR lower_email = $2 LIMIT 2",
    )
    .bind(lower_name)
    .bind(lower_email)
    .fetch_all(executor)
    .await?;
    let mut taken = Taken::default();
    for (id, name, email) in rows {
        if Some(id) == except {
            continue;
        }
        taken.name |= name == lower_name;
        taken.email |= email == lower_email;
    }
    Ok(taken)
}

/// The filter and position of [`list`].
#[derive(Clone, Copy, Debug)]
pub struct ListUsers<'a> {
    /// Only names starting with this lowercase prefix.
    pub lower_name_prefix: Option<&'a str>,
    /// Only names after this lowercase name (the cursor).
    pub after: Option<&'a str>,
    /// At most this many rows.
    pub limit: u32,
}

/// Users ordered by lowercase name.
pub async fn list<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: &ListUsers<'_>,
) -> Result<Vec<UserRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Sqlite>::new(format!("SELECT {USER_COLUMNS} FROM users WHERE 1 = 1"));
    if let Some(prefix) = filter.lower_name_prefix {
        query
            .push(" AND lower_name LIKE ")
            .push_bind(like_prefix(prefix))
            .push(" ESCAPE '\\'");
    }
    if let Some(after) = filter.after {
        query.push(" AND lower_name > ").push_bind(after);
    }
    query
        .push(" ORDER BY lower_name LIMIT ")
        .push_bind(i64::from(filter.limit));
    let rows = query.build_query_as().fetch_all(executor).await?;
    Ok(rows)
}

/// A `LIKE` pattern matching values that start with `prefix`, with `%`, `_` and `\` escaped (for
/// `ESCAPE '\'`).
fn like_prefix(prefix: &str) -> String {
    let mut pattern = String::with_capacity(prefix.len() + 1);
    for c in prefix.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_prefix_escapes_wildcards() {
        assert_eq!(like_prefix("a_b%c\\"), "a\\_b\\%c\\\\%");
        assert_eq!(like_prefix(""), "%");
    }
}
