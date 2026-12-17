//! The OAuth tables (migrations `0024_oauth_applications.sql` and `0025_oauth_flow.sql`): applications,
//! grants, authorization requests, authorization codes and refresh tokens.
//!
//! Rules (formats, expiry, PKCE, who may do what) live in `cove_core::oauth`; this module only stores and
//! finds rows. Secret values (client secrets, request ids, codes, refresh tokens) are never seen here:
//! only their hashes.

use crate::db::Db;
use crate::flag::{Flag, flag};
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{ApplicationId, GrantId, RepoId, TokenId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---- Applications -------------------------------------------------------------------------------------

/// An application as stored, without its secret hash.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ApplicationRow {
    /// The id.
    pub id: ApplicationId,
    /// `user`, `organization` or `instance`.
    pub owner_kind: String,
    /// The owning user or organization; `None` for the instance.
    pub owner_id: Option<UserId>,
    /// The name as given.
    pub name: String,
    /// The public client id.
    pub client_id: String,
    /// Whether the client has a secret.
    #[sqlx(try_from = "Flag")]
    pub confidential: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

macro_rules! application_columns {
    () => {
        "id, owner_kind, owner_id, name, client_id, \
         CASE WHEN secret_hash IS NULL THEN 0 ELSE 1 END AS confidential, created_at, updated_at"
    };
}

/// An application with its secret hash, for authenticating the client.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ApplicationAuth {
    /// The application.
    #[sqlx(flatten)]
    pub application: ApplicationRow,
    /// The lowercase hex SHA-256 of the client secret; `None` for a public client.
    pub secret_hash: Option<String>,
}

/// An application to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewApplication<'a> {
    /// `user`, `organization` or `instance`.
    pub owner_kind: &'a str,
    /// The owning user or organization; `None` for the instance.
    pub owner_id: Option<UserId>,
    /// The name as given.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The public client id.
    pub client_id: &'a str,
    /// The lowercase hex SHA-256 of the client secret; `None` for a public client.
    pub secret_hash: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts an application and returns its id. A client id that exists is [`StoreError::Conflict`].
pub async fn insert_application(
    tx: &mut WriteTx,
    app: &NewApplication<'_>,
) -> Result<ApplicationId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO oauth_applications (owner_kind, owner_id, name, lower_name, client_id, secret_hash, \
         created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) RETURNING id",
    )
    .bind(app.owner_kind)
    .bind(app.owner_id)
    .bind(app.name)
    .bind(app.lower_name)
    .bind(app.client_id)
    .bind(app.secret_hash)
    .bind(app.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Replaces the redirect URIs of an application (in the order given).
pub async fn set_redirect_uris(
    tx: &mut WriteTx,
    application: ApplicationId,
    uris: &[String],
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM oauth_redirect_uris WHERE application_id = $1")
        .bind(application)
        .execute(&mut *tx)
        .await?;
    if uris.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::<Db>::new("INSERT INTO oauth_redirect_uris (application_id, position, uri) ");
    query.push_values(uris.iter().enumerate(), |mut row, (position, uri)| {
        row.push_bind(application)
            .push_bind(i64::try_from(position).unwrap_or(i64::MAX))
            .push_bind(uri.as_str());
    });
    query.build().execute(tx).await?;
    Ok(())
}

/// The redirect URIs of an application, in order.
pub async fn redirect_uris<'e>(
    executor: impl Executor<'e, Database = Db>,
    application: ApplicationId,
) -> Result<Vec<String>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT uri FROM oauth_redirect_uris WHERE application_id = $1 ORDER BY position")
            .bind(application)
            .fetch_all(executor)
            .await?,
    )
}

/// The redirect URIs of several applications at once: `(application, uri)` pairs in order.
pub async fn redirect_uris_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    applications: &[ApplicationId],
) -> Result<Vec<(ApplicationId, String)>, StoreError> {
    if applications.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT application_id, uri FROM oauth_redirect_uris WHERE application_id IN (",
    );
    let mut list = query.separated(", ");
    for application in applications {
        list.push_bind(*application);
    }
    query.push(") ORDER BY application_id, position");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The application with this id.
pub async fn get_application<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: ApplicationId,
) -> Result<Option<ApplicationRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        application_columns!(),
        " FROM oauth_applications WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// The application with this public client id, with its secret hash.
pub async fn find_application<'e>(
    executor: impl Executor<'e, Database = Db>,
    client_id: &str,
) -> Result<Option<ApplicationAuth>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        application_columns!(),
        ", secret_hash FROM oauth_applications WHERE client_id = $1"
    ))
    .bind(client_id)
    .fetch_optional(executor)
    .await?)
}

/// Whether an application of this owner has this lowercase name already, other than `except`.
pub async fn application_name_taken<'e>(
    executor: impl Executor<'e, Database = Db>,
    owner_kind: &str,
    owner_id: Option<UserId>,
    lower_name: &str,
    except: Option<ApplicationId>,
) -> Result<bool, StoreError> {
    let mut query = QueryBuilder::<Db>::new(
        "SELECT EXISTS (SELECT 1 FROM oauth_applications WHERE kind = 'manual' AND lower_name = ",
    );
    query
        .push_bind(lower_name)
        .push(" AND owner_kind = ")
        .push_bind(owner_kind);
    match owner_id {
        Some(owner) => query.push(" AND owner_id = ").push_bind(owner),
        None => query.push(" AND owner_id IS NULL"),
    };
    if let Some(except) = except {
        query.push(" AND id <> ").push_bind(except);
    }
    query.push(")");
    Ok(query.build_query_scalar().fetch_one(executor).await?)
}

/// Renames an application. [`StoreError::NotFound`] when there is none.
pub async fn rename_application(
    tx: &mut WriteTx,
    id: ApplicationId,
    name: &str,
    lower_name: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE oauth_applications SET name = $2, lower_name = $3, updated_at = $4 WHERE id = $1",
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

/// Sets a new secret hash of a confidential application (the old secret stops working).
/// [`StoreError::NotFound`] when there is no such confidential application.
pub async fn set_secret_hash(
    tx: &mut WriteTx,
    id: ApplicationId,
    secret_hash: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let done = sqlx::query(
        "UPDATE oauth_applications SET secret_hash = $2, updated_at = $3 \
         WHERE id = $1 AND secret_hash IS NOT NULL",
    )
    .bind(id)
    .bind(secret_hash)
    .bind(now)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Marks the application as changed (its redirect URIs were replaced).
pub async fn touch_application(
    tx: &mut WriteTx,
    id: ApplicationId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE oauth_applications SET updated_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

// ---- Clients that register themselves (E03.15) -------------------------------------------------------

/// A client of dynamic registration or of a client ID metadata document, as far as the flow needs it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct DynamicClientRow {
    /// The id.
    pub id: ApplicationId,
    /// `registered` or `metadata`.
    pub kind: String,
    /// A `metadata` client's document is fetched again after this time.
    pub refresh_after: Option<Timestamp>,
}

/// A client to insert (the instance owns it; it has no secret).
#[derive(Clone, Copy, Debug)]
pub struct NewDynamicClient<'a> {
    /// `registered` or `metadata`.
    pub kind: &'a str,
    /// The name shown on the consent page.
    pub name: &'a str,
    /// The name in lowercase.
    pub lower_name: &'a str,
    /// The client id (for `metadata` the document's URL).
    pub client_id: &'a str,
    /// Creation time (also the first use).
    pub now: Timestamp,
    /// When the document is fetched again; `None` for `registered`.
    pub refresh_after: Option<Timestamp>,
}

/// Inserts a self-registered client and returns its id. A client id that exists is
/// [`StoreError::Conflict`].
pub async fn insert_dynamic_client(
    tx: &mut WriteTx,
    client: &NewDynamicClient<'_>,
) -> Result<ApplicationId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO oauth_applications (owner_kind, owner_id, name, lower_name, client_id, secret_hash, \
         created_at, updated_at, kind, last_used_at, refresh_after) \
         VALUES ('instance', NULL, $1, $2, $3, NULL, $4, $4, $5, $4, $6) RETURNING id",
    )
    .bind(client.name)
    .bind(client.lower_name)
    .bind(client.client_id)
    .bind(client.now)
    .bind(client.kind)
    .bind(client.refresh_after)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The self-registered client with this client id; `None` for none and for a manual application.
pub async fn find_dynamic_client<'e>(
    executor: impl Executor<'e, Database = Db>,
    client_id: &str,
) -> Result<Option<DynamicClientRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, kind, refresh_after FROM oauth_applications WHERE client_id = $1 AND kind <> 'manual'",
    )
    .bind(client_id)
    .fetch_optional(executor)
    .await?)
}

/// Replaces name and refresh time of a `metadata` client after its document was fetched again.
pub async fn update_metadata_client(
    tx: &mut WriteTx,
    id: ApplicationId,
    name: &str,
    lower_name: &str,
    now: Timestamp,
    refresh_after: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE oauth_applications SET name = $2, lower_name = $3, updated_at = $4, refresh_after = $5 \
         WHERE id = $1 AND kind = 'metadata'",
    )
    .bind(id)
    .bind(name)
    .bind(lower_name)
    .bind(now)
    .bind(refresh_after)
    .execute(tx)
    .await?;
    Ok(())
}

/// Records that the client took part in a flow, at most once per `min_gap_millis`.
pub async fn touch_used(
    tx: &mut WriteTx,
    id: ApplicationId,
    now: Timestamp,
    min_gap_millis: i64,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE oauth_applications SET last_used_at = $2 \
         WHERE id = $1 AND kind <> 'manual' AND (last_used_at IS NULL OR last_used_at <= $3)",
    )
    .bind(id)
    .bind(now)
    .bind(Timestamp::from_unix_millis(now.as_unix_millis() - min_gap_millis))
    .execute(tx)
    .await?;
    Ok(())
}

/// The self-registered clients not used since `cutoff` (at most `limit`).
pub async fn unused_dynamic_clients<'e>(
    executor: impl Executor<'e, Database = Db>,
    cutoff: Timestamp,
    limit: u32,
) -> Result<Vec<ApplicationId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM oauth_applications WHERE kind <> 'manual' AND COALESCE(last_used_at, created_at) < $1 \
         ORDER BY id LIMIT $2",
    )
    .bind(cutoff)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?)
}

/// How many self-registered clients of this kind exist.
pub async fn count_dynamic_clients<'e>(
    executor: impl Executor<'e, Database = Db>,
    kind: &str,
) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM oauth_applications WHERE kind = $1")
            .bind(kind)
            .fetch_one(executor)
            .await?,
    )
}

/// The filter and position of [`list_applications`].
#[derive(Clone, Copy, Debug)]
pub struct ListApplications<'a> {
    /// `user`, `organization` or `instance`.
    pub owner_kind: &'a str,
    /// The owner (not for the instance).
    pub owner_id: Option<UserId>,
    /// Only ids after this one (the cursor).
    pub after: Option<ApplicationId>,
    /// At most this many rows.
    pub limit: u32,
}

/// The applications of an owner, ordered by id.
pub async fn list_applications<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListApplications<'_>,
) -> Result<Vec<ApplicationRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        application_columns!(),
        " FROM oauth_applications WHERE kind = 'manual' AND owner_kind = "
    ));
    query.push_bind(filter.owner_kind);
    match filter.owner_id {
        Some(owner) => query.push(" AND owner_id = ").push_bind(owner),
        None => query.push(" AND owner_id IS NULL"),
    };
    if let Some(after) = filter.after {
        query.push(" AND id > ").push_bind(after);
    }
    query
        .push(" ORDER BY id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Deletes an application with its grants, their access tokens, codes and refresh tokens. Returns whether
/// it existed.
pub async fn delete_application(tx: &mut WriteTx, id: ApplicationId) -> Result<bool, StoreError> {
    // Explicit, so the tokens go even where the cascade is not enforced.
    sqlx::query(
        "DELETE FROM access_token_repositories WHERE token_id IN (SELECT t.id FROM access_tokens t \
         JOIN oauth_grants g ON g.id = t.oauth_grant_id WHERE g.application_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM access_tokens WHERE oauth_grant_id IN (SELECT id FROM oauth_grants WHERE application_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let done = sqlx::query("DELETE FROM oauth_applications WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

// ---- Grants -------------------------------------------------------------------------------------------

/// A grant as stored, with the name and client id of its application.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct GrantRow {
    /// The id.
    pub id: GrantId,
    /// The user who consented.
    pub user_id: UserId,
    /// The application.
    pub application_id: ApplicationId,
    /// The application's name.
    pub application_name: String,
    /// The application's public client id.
    pub client_id: String,
    /// The scopes in their text form.
    pub scopes: String,
    /// Whether the grant is restricted to the repositories of `oauth_grant_repositories`.
    #[sqlx(try_from = "Flag")]
    pub restricted: bool,
    /// The audience of the grant's access tokens (the canonical resource URL); `None`: any interface.
    pub audience: Option<String>,
    /// When the user consented.
    pub created_at: Timestamp,
    /// The identity scopes (`openid profile email groups`, space-separated); empty for none.
    pub identity_scopes: String,
    /// When the user signed in (the `auth_time` of ID tokens); `None` when unknown.
    pub auth_time: Option<Timestamp>,
}

macro_rules! grant_columns {
    () => {
        "g.id, g.user_id, g.application_id, a.name AS application_name, a.client_id, \
         g.scopes, g.restricted, g.audience, g.created_at, g.identity_scopes, g.auth_time"
    };
}

/// A grant to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewGrant<'a> {
    /// The user who consented.
    pub user_id: UserId,
    /// The application.
    pub application_id: ApplicationId,
    /// The scopes in their text form.
    pub scopes: &'a str,
    /// Whether the grant is restricted to repositories (inserted with [`insert_grant_repositories`]).
    pub restricted: bool,
    /// The identity scopes, space-separated.
    pub identity_scopes: &'a str,
    /// When the user signed in.
    pub auth_time: Option<Timestamp>,
    /// The audience of the grant's access tokens (canonical resource URL).
    pub audience: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a grant and returns its id.
pub async fn insert_grant(tx: &mut WriteTx, grant: &NewGrant<'_>) -> Result<GrantId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO oauth_grants (user_id, application_id, scopes, restricted, created_at, identity_scopes, \
         auth_time, audience) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(grant.user_id)
    .bind(grant.application_id)
    .bind(grant.scopes)
    .bind(flag(grant.restricted))
    .bind(grant.now)
    .bind(grant.identity_scopes)
    .bind(grant.auth_time)
    .bind(grant.audience)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Restricts a grant to repositories (one statement).
pub async fn insert_grant_repositories(
    tx: &mut WriteTx,
    grant: GrantId,
    repositories: &[RepoId],
) -> Result<(), StoreError> {
    if repositories.is_empty() {
        return Ok(());
    }
    let mut query =
        QueryBuilder::<Db>::new("INSERT INTO oauth_grant_repositories (grant_id, repository_id) ");
    query.push_values(repositories, |mut row, repo| {
        row.push_bind(grant).push_bind(*repo);
    });
    query.build().execute(tx).await?;
    Ok(())
}

/// The grant with this id.
pub async fn get_grant<'e>(
    executor: impl Executor<'e, Database = Db>,
    id: GrantId,
) -> Result<Option<GrantRow>, StoreError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        grant_columns!(),
        " FROM oauth_grants g JOIN oauth_applications a ON a.id = g.application_id WHERE g.id = $1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await?)
}

/// The repositories of a grant, ordered.
pub async fn grant_repositories<'e>(
    executor: impl Executor<'e, Database = Db>,
    grant: GrantId,
) -> Result<Vec<RepoId>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT repository_id FROM oauth_grant_repositories WHERE grant_id = $1 ORDER BY repository_id",
    )
    .bind(grant)
    .fetch_all(executor)
    .await?)
}

/// The restrictions of several grants at once: `(grant, repository)` pairs.
pub async fn grant_repositories_of<'e>(
    executor: impl Executor<'e, Database = Db>,
    grants: &[GrantId],
) -> Result<Vec<(GrantId, RepoId)>, StoreError> {
    if grants.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Db>::new(
        "SELECT grant_id, repository_id FROM oauth_grant_repositories WHERE grant_id IN (",
    );
    let mut list = query.separated(", ");
    for grant in grants {
        list.push_bind(*grant);
    }
    query.push(") ORDER BY grant_id, repository_id");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The filter and position of [`list_grants`].
#[derive(Clone, Copy, Debug)]
pub struct ListGrants {
    /// Whose grants.
    pub user: UserId,
    /// Only ids after this one (the cursor).
    pub after: Option<GrantId>,
    /// At most this many rows.
    pub limit: u32,
}

/// A user's grants ordered by id.
pub async fn list_grants<'e>(
    executor: impl Executor<'e, Database = Db>,
    filter: &ListGrants,
) -> Result<Vec<GrantRow>, StoreError> {
    let mut query = QueryBuilder::<Db>::new(concat!(
        "SELECT ",
        grant_columns!(),
        " FROM oauth_grants g JOIN oauth_applications a ON a.id = g.application_id WHERE g.user_id = "
    ));
    query.push_bind(filter.user);
    if let Some(after) = filter.after {
        query.push(" AND g.id > ").push_bind(after);
    }
    query
        .push(" ORDER BY g.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Deletes a grant with its access tokens, refresh tokens and repository restriction. Returns whether it
/// existed. The codes it was made from stay (without the grant) until they expire.
pub async fn delete_grant(tx: &mut WriteTx, id: GrantId) -> Result<bool, StoreError> {
    // Explicit, so the tokens go even where the cascade is not enforced.
    sqlx::query(
        "DELETE FROM access_token_repositories WHERE token_id IN (SELECT id FROM access_tokens WHERE oauth_grant_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM access_tokens WHERE oauth_grant_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM oauth_refresh_tokens WHERE grant_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM oauth_grant_repositories WHERE grant_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE oauth_codes SET grant_id = NULL WHERE grant_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM oauth_grants WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the access tokens of a grant that expired at or before `now`, with their restrictions.
pub async fn delete_expired_grant_tokens(
    tx: &mut WriteTx,
    grant: GrantId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "DELETE FROM access_token_repositories WHERE token_id IN (SELECT id FROM access_tokens \
         WHERE oauth_grant_id = $1 AND expires_at IS NOT NULL AND expires_at <= $2)",
    )
    .bind(grant)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM access_tokens WHERE oauth_grant_id = $1 AND expires_at IS NOT NULL AND expires_at <= $2",
    )
    .bind(grant)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The grant and application an access token was issued under; `None` for a token made by hand.
pub async fn grant_of_token<'e>(
    executor: impl Executor<'e, Database = Db>,
    token: TokenId,
) -> Result<Option<(GrantId, ApplicationId)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT g.id, g.application_id FROM access_tokens t JOIN oauth_grants g ON g.id = t.oauth_grant_id \
         WHERE t.id = $1",
    )
    .bind(token)
    .fetch_optional(executor)
    .await?)
}

// ---- Authorization requests ---------------------------------------------------------------------------

/// An authorization request waiting for the user's decision.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RequestRow {
    /// The id.
    pub id: i64,
    /// The user who must decide.
    pub user_id: UserId,
    /// The application asking.
    pub application_id: ApplicationId,
    /// Where the code or the error goes.
    pub redirect_uri: String,
    /// Whether the request named the redirect URI itself.
    #[sqlx(try_from = "Flag")]
    pub redirect_given: bool,
    /// The client's `state`, passed through.
    pub state: Option<String>,
    /// The PKCE challenge.
    pub code_challenge: String,
    /// The scopes in their text form.
    pub scopes: String,
    /// The repositories as comma-separated ids; `None` when not restricted.
    pub repositories: Option<String>,
    /// The identity scopes, space-separated.
    pub identity_scopes: String,
    /// The client's `nonce`.
    pub nonce: Option<String>,
    /// When the user signed in.
    pub auth_time: Option<Timestamp>,
    /// The resource the request named (canonical); `None` when it named none.
    pub resource: Option<String>,
    /// When the request expires.
    pub expires_at: Timestamp,
}

/// An authorization request to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewRequest<'a> {
    /// The lowercase hex SHA-256 of the request id.
    pub request_hash: &'a str,
    /// The user who must decide.
    pub user_id: UserId,
    /// The application asking.
    pub application_id: ApplicationId,
    /// Where the code or the error goes.
    pub redirect_uri: &'a str,
    /// Whether the request named the redirect URI itself.
    pub redirect_given: bool,
    /// The client's `state`.
    pub state: Option<&'a str>,
    /// The PKCE challenge.
    pub code_challenge: &'a str,
    /// The scopes in their text form.
    pub scopes: &'a str,
    /// The repositories as comma-separated ids.
    pub repositories: Option<&'a str>,
    /// The identity scopes, space-separated.
    pub identity_scopes: &'a str,
    /// The client's `nonce`.
    pub nonce: Option<&'a str>,
    /// When the user signed in.
    pub auth_time: Option<Timestamp>,
    /// The resource the request named (canonical).
    pub resource: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
}

/// Inserts an authorization request.
pub async fn insert_request(tx: &mut WriteTx, request: &NewRequest<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO oauth_authorization_requests (request_hash, user_id, application_id, redirect_uri, \
         redirect_given, state, code_challenge, scopes, repositories, created_at, expires_at, identity_scopes, \
         nonce, auth_time, resource) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(request.request_hash)
    .bind(request.user_id)
    .bind(request.application_id)
    .bind(request.redirect_uri)
    .bind(flag(request.redirect_given))
    .bind(request.state)
    .bind(request.code_challenge)
    .bind(request.scopes)
    .bind(request.repositories)
    .bind(request.now)
    .bind(request.expires_at)
    .bind(request.identity_scopes)
    .bind(request.nonce)
    .bind(request.auth_time)
    .bind(request.resource)
    .execute(tx)
    .await?;
    Ok(())
}

/// The request with this id hash.
pub async fn find_request<'e>(
    executor: impl Executor<'e, Database = Db>,
    request_hash: &str,
) -> Result<Option<RequestRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, user_id, application_id, redirect_uri, redirect_given, state, code_challenge, scopes, \
         repositories, identity_scopes, nonce, auth_time, resource, expires_at FROM oauth_authorization_requests WHERE request_hash = $1",
    )
    .bind(request_hash)
    .fetch_optional(executor)
    .await?)
}

/// Deletes a request (it is decided). Returns whether it existed.
pub async fn delete_request(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM oauth_authorization_requests WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes the requests that expired at or before `now`, and the codes that expired before `code_cutoff`.
pub async fn delete_expired_flow_rows(
    tx: &mut WriteTx,
    now: Timestamp,
    code_cutoff: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM oauth_authorization_requests WHERE expires_at <= $1")
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM oauth_codes WHERE expires_at <= $1")
        .bind(code_cutoff)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM oauth_refresh_tokens WHERE expires_at <= $1")
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

// ---- Authorization codes ------------------------------------------------------------------------------

/// An authorization code as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CodeRow {
    /// The id.
    pub id: i64,
    /// The user who consented.
    pub user_id: UserId,
    /// The application the code was issued to.
    pub application_id: ApplicationId,
    /// The redirect URI the code was sent to.
    pub redirect_uri: String,
    /// Whether the authorization request named it.
    #[sqlx(try_from = "Flag")]
    pub redirect_given: bool,
    /// The PKCE challenge.
    pub code_challenge: String,
    /// The scopes in their text form.
    pub scopes: String,
    /// The repositories as comma-separated ids; `None` when not restricted.
    pub repositories: Option<String>,
    /// The identity scopes, space-separated.
    pub identity_scopes: String,
    /// The `nonce` of the authorization request.
    pub nonce: Option<String>,
    /// When the user signed in.
    pub auth_time: Option<Timestamp>,
    /// The resource of the authorization request (canonical); `None` when it named none.
    pub resource: Option<String>,
    /// When the code expires.
    pub expires_at: Timestamp,
    /// When it was exchanged; `None` while it was not.
    pub used_at: Option<Timestamp>,
    /// The grant it made; `None` before the exchange or when the grant is gone.
    pub grant_id: Option<GrantId>,
}

/// A code to insert.
#[derive(Clone, Copy, Debug)]
pub struct NewCode<'a> {
    /// The lowercase hex SHA-256 of the code.
    pub code_hash: &'a str,
    /// The user who consented.
    pub user_id: UserId,
    /// The application.
    pub application_id: ApplicationId,
    /// The redirect URI.
    pub redirect_uri: &'a str,
    /// Whether the authorization request named it.
    pub redirect_given: bool,
    /// The PKCE challenge.
    pub code_challenge: &'a str,
    /// The scopes in their text form.
    pub scopes: &'a str,
    /// The repositories as comma-separated ids.
    pub repositories: Option<&'a str>,
    /// The identity scopes, space-separated.
    pub identity_scopes: &'a str,
    /// The `nonce` of the authorization request.
    pub nonce: Option<&'a str>,
    /// When the user signed in.
    pub auth_time: Option<Timestamp>,
    /// The resource of the authorization request (canonical).
    pub resource: Option<&'a str>,
    /// Creation time.
    pub now: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
}

/// Inserts an authorization code.
pub async fn insert_code(tx: &mut WriteTx, code: &NewCode<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO oauth_codes (code_hash, user_id, application_id, redirect_uri, redirect_given, \
         code_challenge, scopes, repositories, created_at, expires_at, identity_scopes, nonce, auth_time, resource) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(code.code_hash)
    .bind(code.user_id)
    .bind(code.application_id)
    .bind(code.redirect_uri)
    .bind(flag(code.redirect_given))
    .bind(code.code_challenge)
    .bind(code.scopes)
    .bind(code.repositories)
    .bind(code.now)
    .bind(code.expires_at)
    .bind(code.identity_scopes)
    .bind(code.nonce)
    .bind(code.auth_time)
    .bind(code.resource)
    .execute(tx)
    .await?;
    Ok(())
}

/// The code with this hash.
pub async fn find_code<'e>(
    executor: impl Executor<'e, Database = Db>,
    code_hash: &str,
) -> Result<Option<CodeRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, user_id, application_id, redirect_uri, redirect_given, code_challenge, scopes, \
         repositories, identity_scopes, nonce, auth_time, resource, expires_at, used_at, grant_id FROM oauth_codes WHERE code_hash = $1",
    )
    .bind(code_hash)
    .fetch_optional(executor)
    .await?)
}

/// Marks a code as exchanged for a grant.
pub async fn mark_code_used(
    tx: &mut WriteTx,
    id: i64,
    grant: GrantId,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE oauth_codes SET used_at = $2, grant_id = $3 WHERE id = $1")
        .bind(id)
        .bind(now)
        .bind(grant)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes a code (refused: it can never be used).
pub async fn delete_code(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM oauth_codes WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

// ---- Refresh tokens -----------------------------------------------------------------------------------

/// A refresh token as stored, with the application and user of its grant.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RefreshRow {
    /// The id.
    pub id: i64,
    /// The grant.
    pub grant_id: GrantId,
    /// The application of the grant.
    pub application_id: ApplicationId,
    /// The user of the grant.
    pub user_id: UserId,
    /// When the token expires.
    pub expires_at: Timestamp,
    /// When it was used (rotated); `None` while it is the current token.
    pub rotated_at: Option<Timestamp>,
}

/// Inserts a refresh token.
pub async fn insert_refresh(
    tx: &mut WriteTx,
    grant: GrantId,
    token_hash: &str,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO oauth_refresh_tokens (grant_id, token_hash, created_at, expires_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(grant)
    .bind(token_hash)
    .bind(now)
    .bind(expires_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// The refresh token with this hash.
pub async fn find_refresh<'e>(
    executor: impl Executor<'e, Database = Db>,
    token_hash: &str,
) -> Result<Option<RefreshRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.grant_id, g.application_id, g.user_id, r.expires_at, r.rotated_at \
         FROM oauth_refresh_tokens r JOIN oauth_grants g ON g.id = r.grant_id WHERE r.token_hash = $1",
    )
    .bind(token_hash)
    .fetch_optional(executor)
    .await?)
}

/// Marks a refresh token as used.
pub async fn mark_refresh_rotated(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE oauth_refresh_tokens SET rotated_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}
