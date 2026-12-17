//! The `users` table: user accounts (migrations `0002_users.sql`, `0011_organizations.sql`).
//!
//! Rules (name forms, permissions, passwords) live in `cove-core`; this module only stores and finds rows.
//! Names and e-mail addresses are looked up by their lowercase form, which the caller computes.
//!
//! The table also holds organizations (`kind = 'organization'`, see `crate::orgs`): users and
//! organizations share one namespace. Every function here reads and writes users (`kind = 'user'`) only,
//! except where it says otherwise: [`taken`] and [`name_taken`] look at the names of both kinds, and
//! [`get_owner`] and [`get_owner_by_lower_name`] find owners of either kind.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// The columns of [`UserRow`], in its order.
pub(crate) const USER_COLUMNS: &str =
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
    #[sqlx(try_from = "Flag")]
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
    .bind(flag(user.is_admin))
    .bind(user.state)
    .bind(user.password_hash)
    .bind(user.now)
    .fetch_one(&mut *tx)
    .await?;
    // The address is the user's primary one; a user is taken as verified (an administrator or the system
    // made them, or the sign-up unverifies it right after, see `crate::mail::unverify_primary`).
    if !user.email.is_empty() {
        sqlx::query(
            "INSERT INTO user_emails (user_id, email, lower_email, is_primary, verified_at, public, created_at) \
             VALUES ($1, $2, $3, 1, $4, 0, $4)",
        )
        .bind(id)
        .bind(user.email)
        .bind(user.lower_email)
        .bind(user.now)
        .execute(tx)
        .await?;
    }
    Ok(id)
}

/// Which of a name and an e-mail address belong to users other than `except`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// A user other than `except` has the name.
    pub name: bool,
    /// A user other than `except` has the e-mail address.
    pub email: bool,
    /// The name is an old name of a renamed owner (`owner_redirects`); a new owner of the name takes it
    /// back.
    pub redirect: bool,
}

/// Whether `lower_name` is the name of a user or an organization, or `lower_email` the e-mail address of
/// a user, other than `except`, and whether the name leads to a renamed owner, in one query.
pub async fn taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
    lower_email: &str,
    except: Option<UserId>,
) -> Result<Taken, StoreError> {
    // At most four rows: one owner per name, one user per e-mail address (twice: the user and the address
    // table), one redirect per name.
    let rows: Vec<(UserId, String, String, Flag)> = sqlx::query_as(
        "SELECT id, lower_name, lower_email, FALSE FROM users \
         WHERE lower_name = $1 OR (lower_email = $2 AND kind = 'user') \
         UNION ALL SELECT owner_id, lower_name, '', TRUE FROM owner_redirects WHERE lower_name = $1 \
         UNION ALL SELECT user_id, '', lower_email, FALSE FROM user_emails WHERE lower_email = $2 \
         LIMIT 4",
    )
    .bind(lower_name)
    .bind(lower_email)
    .fetch_all(executor)
    .await?;
    let mut taken = Taken::default();
    for (id, name, email, redirect) in rows {
        if redirect.0 {
            taken.redirect = true;
            continue;
        }
        if Some(id) == except {
            continue;
        }
        taken.name |= name == lower_name;
        taken.email |= !email.is_empty() && email == lower_email;
    }
    Ok(taken)
}

/// The user with this id.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: UserId,
) -> Result<Option<UserRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, name, lower_name, email, lower_email, display_name, is_admin, state, created_at, \
         updated_at FROM users WHERE id = $1 AND kind = 'user'",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The user with this lowercase name.
pub async fn get_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
) -> Result<Option<UserRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, name, lower_name, email, lower_email, display_name, is_admin, state, created_at, \
         updated_at FROM users WHERE lower_name = $1 AND kind = 'user'",
    )
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// A user with the password hash, for signing in.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LoginRow {
    /// The user.
    #[sqlx(flatten)]
    pub user: UserRow,
    /// The PHC string, `None` when the user has no password.
    pub password_hash: Option<String>,
}

/// The user whose lowercase name or lowercase e-mail address is `lower_login`, with the password hash.
/// A name match wins (names cannot contain `@`, addresses must, so both cannot match different users of
/// valid data).
pub async fn find_login<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_login: &str,
) -> Result<Option<LoginRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, name, lower_name, email, lower_email, display_name, is_admin, state, created_at, \
         updated_at, password_hash FROM users WHERE (lower_name = $1 OR lower_email = $1) AND kind = 'user' \
         ORDER BY CASE WHEN lower_name = $1 THEN 0 ELSE 1 END LIMIT 1",
    )
    .bind(lower_login)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The password hash of a user: `None` when there is no such user, `Some(None)` when it has no password.
pub async fn password_hash<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: UserId,
) -> Result<Option<Option<String>>, StoreError> {
    let hash = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(hash)
}

/// The changeable fields of a user, written together by [`update`].
#[derive(Clone, Copy, Debug)]
pub struct UserUpdate<'a> {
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
    /// The time of the change.
    pub now: Timestamp,
}

/// Writes the changeable fields of a user. [`StoreError::NotFound`] when there is no such user.
pub async fn update(tx: &mut WriteTx, id: UserId, user: &UserUpdate<'_>) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE users SET email = $2, lower_email = $3, display_name = $4, is_admin = $5, state = $6, \
         updated_at = $7 WHERE id = $1 AND kind = 'user'",
    )
    .bind(id)
    .bind(user.email)
    .bind(user.lower_email)
    .bind(user.display_name)
    .bind(flag(user.is_admin))
    .bind(user.state)
    .bind(user.now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Sets (or with `None` removes) the password hash of a user and marks the change.
/// [`StoreError::NotFound`] when there is no such user.
pub async fn set_password_hash(
    tx: &mut WriteTx,
    id: UserId,
    hash: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done =
        sqlx::query("UPDATE users SET password_hash = $2, updated_at = $3 WHERE id = $1 AND kind = 'user'")
            .bind(id)
            .bind(hash)
            .bind(now)
            .execute(tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Replaces the password hash `old` by `new` (the same password with new hashing parameters) if it is
/// still `old`. Not a change of the account: `updated_at` stays. Returns whether it was replaced.
pub async fn replace_password_hash(
    tx: &mut WriteTx,
    id: UserId,
    old: &str,
    new: &str,
) -> Result<bool, StoreError> {
    let done = sqlx::query("UPDATE users SET password_hash = $3 WHERE id = $1 AND password_hash = $2")
        .bind(id)
        .bind(old)
        .bind(new)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether an active administrator other than `except` exists.
pub async fn other_active_admin_exists<'e>(
    executor: impl Executor<'e, Database = Db>,
    except: UserId,
) -> Result<bool, StoreError> {
    let exists = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users WHERE is_admin = 1 AND state = 'active' AND id <> $1)",
    )
    .bind(except)
    .fetch_one(executor)
    .await?;
    Ok(exists)
}

/// Whether any active administrator exists.
pub async fn active_admin_exists<'e>(executor: impl Executor<'e, Database = Db>) -> Result<bool, StoreError> {
    let exists =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE is_admin = 1 AND state = 'active')")
            .fetch_one(executor)
            .await?;
    Ok(exists)
}

/// Whether a user other than `except` has the lowercase e-mail address.
pub async fn email_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_email: &str,
    except: UserId,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users WHERE lower_email = $1 AND kind = 'user' AND id <> $2) \
         OR EXISTS (SELECT 1 FROM user_emails WHERE lower_email = $1 AND user_id <> $2)",
    )
    .bind(lower_email)
    .bind(except)
    .fetch_one(executor)
    .await?;
    Ok(taken)
}

/// Whether a user or an organization other than `except` has the lowercase name `lower_name` (the one
/// namespace of owners).
pub async fn name_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
    except: Option<UserId>,
) -> Result<bool, StoreError> {
    let taken = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users WHERE lower_name = $1 AND id <> COALESCE($2, 0))",
    )
    .bind(lower_name)
    .bind(except)
    .fetch_one(executor)
    .await?;
    Ok(taken)
}

/// An owner of repositories: a user or an organization.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct OwnerRow {
    /// The id.
    pub id: UserId,
    /// The name as given.
    pub name: String,
    /// The name in lowercase.
    pub lower_name: String,
    /// `user` or `organization`.
    pub kind: String,
    /// `public`, `limited` or `private` (users: `public`).
    pub visibility: String,
    /// `active` or `disabled` (organizations: `active`).
    pub state: String,
}

/// The owner (user or organization) with this id.
pub async fn get_owner<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: UserId,
) -> Result<Option<OwnerRow>, StoreError> {
    let row = sqlx::query_as("SELECT id, name, lower_name, kind, visibility, state FROM users WHERE id = $1")
        .bind(id)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// The owner (user or organization) with this lowercase name. Old names of renamed owners do not lead
/// anywhere here.
pub async fn get_owner_by_lower_name<'e>(
    executor: impl Executor<'e, Database = Db>,
    lower_name: &str,
) -> Result<Option<OwnerRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, name, lower_name, kind, visibility, state FROM users WHERE lower_name = $1",
    )
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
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
    executor: impl Executor<'e, Database = Db>,
    filter: &ListUsers<'_>,
) -> Result<Vec<UserRow>, StoreError> {
    // Only constants are formatted into the SQL; values are bound.
    let mut query = QueryBuilder::<Db>::new(format!("SELECT {USER_COLUMNS} FROM users WHERE kind = 'user'"));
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
pub(crate) fn like_prefix(prefix: &str) -> String {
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

/// A `LIKE` pattern matching values that contain `text`, with `%`, `_` and `\` escaped (for
/// `ESCAPE '\'`).
pub(crate) fn like_contains(text: &str) -> String {
    let mut pattern = like_prefix(text);
    pattern.insert(0, '%');
    pattern
}

/// Gives a user a new name (`name_taken` is checked by the caller). [`StoreError::NotFound`] when there is
/// no such user.
pub async fn rename(
    tx: &mut WriteTx,
    id: UserId,
    name: &str,
    lower_name: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE users SET name = $2, lower_name = $3, updated_at = $4 WHERE id = $1 AND kind = 'user'",
    )
    .bind(id)
    .bind(name)
    .bind(lower_name)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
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
