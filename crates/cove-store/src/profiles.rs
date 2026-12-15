//! Profiles, preferences and avatars of users (migration `0023_user_profiles.sql`).
//!
//! A user without a row has the defaults; the rules (lengths, languages, the avatar's form) are in
//! `cove-core`.

use sqlx::Executor;
use sqlx::sqlite::Sqlite;

use crate::error::StoreError;
use crate::ids::UserId;
use crate::store::WriteTx;
use crate::time::Timestamp;

/// A profile as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ProfileRow {
    /// The biography, empty when not given.
    pub biography: String,
    /// The website, empty when not given.
    pub website: String,
    /// A language tag, empty: follow the browser.
    pub language: String,
    /// `system`, `light` or `dark`.
    pub theme: String,
    /// The form of German (`formal`, `informal`), empty: the instance's default (migration 0059).
    pub german_address: String,
    /// The time of the last change.
    pub updated_at: Timestamp,
}

/// The profile of a user; `None` when the user never saved one.
pub async fn get<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Option<ProfileRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT biography, website, language, theme, german_address, updated_at FROM user_profiles WHERE user_id = $1",
    )
    .bind(user)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Writes the profile of a user, replacing an earlier one.
pub async fn set(tx: &mut WriteTx, user: UserId, profile: &ProfileRow) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO user_profiles (user_id, biography, website, language, theme, german_address, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (user_id) DO UPDATE SET biography = excluded.biography, website = excluded.website, \
         language = excluded.language, theme = excluded.theme, german_address = excluded.german_address, \
         updated_at = excluded.updated_at",
    )
    .bind(user)
    .bind(&profile.biography)
    .bind(&profile.website)
    .bind(&profile.language)
    .bind(&profile.theme)
    .bind(&profile.german_address)
    .bind(profile.updated_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// An avatar as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct AvatarRow {
    /// The media type of `data` (`image/png`).
    pub content_type: String,
    /// The picture.
    pub data: Vec<u8>,
    /// When it was uploaded.
    pub updated_at: Timestamp,
}

/// The avatar of a user, if they uploaded one.
pub async fn get_avatar<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Option<AvatarRow>, StoreError> {
    let row = sqlx::query_as("SELECT content_type, data, updated_at FROM user_avatars WHERE user_id = $1")
        .bind(user)
        .fetch_optional(executor)
        .await?;
    Ok(row)
}

/// When the avatar was uploaded; `None` without an avatar. Does not load the picture.
pub async fn avatar_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    user: UserId,
) -> Result<Option<Timestamp>, StoreError> {
    let version = sqlx::query_scalar("SELECT updated_at FROM user_avatars WHERE user_id = $1")
        .bind(user)
        .fetch_optional(executor)
        .await?;
    Ok(version)
}

/// Stores the avatar of a user, replacing an earlier one.
pub async fn set_avatar(tx: &mut WriteTx, user: UserId, avatar: &AvatarRow) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO user_avatars (user_id, content_type, data, updated_at) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (user_id) DO UPDATE SET content_type = excluded.content_type, data = excluded.data, \
         updated_at = excluded.updated_at",
    )
    .bind(user)
    .bind(&avatar.content_type)
    .bind(&avatar.data)
    .bind(avatar.updated_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes the avatar; whether there was one.
pub async fn delete_avatar(tx: &mut WriteTx, user: UserId) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM user_avatars WHERE user_id = $1")
        .bind(user)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}
