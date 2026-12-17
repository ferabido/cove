//! The package tables (migrations `0145_packages.sql`, `0146_package_settings.sql`,
//! `0147_container_registry.sql`): packages, versions, files and blobs, the quota and cleanup rules of
//! owners, container upload sessions and registry tokens.
//!
//! Rules (who may read, publish and delete, quotas, events) live in `cove-core`; this module stores and
//! finds rows. The bytes of a blob are not here: a blob row names its object in the object store by the
//! SHA-256 of the content. Lists are keyset-paginated.

use sqlx::sqlite::Sqlite;
use sqlx::{Executor, QueryBuilder};

use crate::error::StoreError;
use crate::ids::{PackageBlobId, PackageFileId, PackageId, PackageVersionId, RepoId, UserId};
use crate::store::WriteTx;
use crate::time::Timestamp;

// ---------------------------------------------------------------------------------------------------
// Blobs

/// A blob as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct BlobRow {
    /// The id.
    pub id: PackageBlobId,
    /// SHA-256 of the content: the key of the object.
    pub sha256: String,
    /// The size in bytes.
    pub size: i64,
    /// MD5, lowercase hexadecimal.
    pub md5: String,
    /// SHA-1, lowercase hexadecimal.
    pub sha1: String,
    /// SHA-512, lowercase hexadecimal.
    pub sha512: String,
    /// When the first file used it.
    pub created_at: Timestamp,
}

/// A new blob for [`insert_blob`].
#[derive(Clone, Copy, Debug)]
pub struct NewBlob<'a> {
    /// SHA-256 of the content.
    pub sha256: &'a str,
    /// The size in bytes.
    pub size: i64,
    /// MD5.
    pub md5: &'a str,
    /// SHA-1.
    pub sha1: &'a str,
    /// SHA-512.
    pub sha512: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// The blob with this SHA-256.
pub async fn get_blob_by_sha256<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    sha256: &str,
) -> Result<Option<BlobRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT id, sha256, size, md5, sha1, sha512, created_at FROM package_blobs WHERE sha256 = $1",
    )
    .bind(sha256)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Inserts a blob; one that exists already (the same content) is returned as it is.
pub async fn insert_blob(tx: &mut WriteTx, blob: &NewBlob<'_>) -> Result<BlobRow, StoreError> {
    if let Some(found) = get_blob_by_sha256(&mut *tx, blob.sha256).await? {
        return Ok(found);
    }
    let row = sqlx::query_as(
        "INSERT INTO package_blobs (sha256, size, md5, sha1, sha512, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id, sha256, size, md5, sha1, sha512, created_at",
    )
    .bind(blob.sha256)
    .bind(blob.size)
    .bind(blob.md5)
    .bind(blob.sha1)
    .bind(blob.sha512)
    .bind(blob.now)
    .fetch_one(tx)
    .await?;
    Ok(row)
}

/// Blobs no file uses, created before `before`; at most `limit`.
pub async fn unused_blobs<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<BlobRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT b.id, b.sha256, b.size, b.md5, b.sha1, b.sha512, b.created_at FROM package_blobs b \
         WHERE b.created_at <= $1 AND NOT EXISTS (SELECT 1 FROM package_files f WHERE f.blob_id = b.id) \
         ORDER BY b.id LIMIT $2",
    )
    .bind(before)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// Deletes a blob row; one that a file still uses stays (the foreign key refuses it: `false`).
pub async fn delete_blob(tx: &mut WriteTx, id: PackageBlobId) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "DELETE FROM package_blobs WHERE id = $1 AND NOT EXISTS \
         (SELECT 1 FROM package_files f WHERE f.blob_id = $1)",
    )
    .bind(id)
    .execute(tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether a blob row names the object `sha256`: the cleanup of the attachments must keep it.
pub async fn blob_in_use<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    sha256: &str,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM package_blobs WHERE sha256 = $1)")
        .bind(sha256)
        .fetch_one(executor)
        .await?;
    Ok(found)
}

// ---------------------------------------------------------------------------------------------------
// Packages

/// A package as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PackageRow {
    /// The id.
    pub id: PackageId,
    /// The owner (a user or an organization).
    pub owner_id: UserId,
    /// The type name (`generic`, `container`, ...).
    #[sqlx(rename = "type")]
    pub kind: String,
    /// The name as given.
    pub name: String,
    /// The name in lowercase.
    pub lower_name: String,
    /// The linked repository.
    pub repository_id: Option<RepoId>,
    /// Creation time.
    pub created_at: Timestamp,
}

/// The package `id`.
pub async fn get_package<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: PackageId,
) -> Result<Option<PackageRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT p.id, p.owner_id, p.type, p.name, p.lower_name, p.repository_id, p.created_at \
         FROM packages p WHERE p.id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The package of an owner by type and lowercase name.
pub async fn find_package<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
    kind: &str,
    lower_name: &str,
) -> Result<Option<PackageRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT p.id, p.owner_id, p.type, p.name, p.lower_name, p.repository_id, p.created_at \
         FROM packages p WHERE p.owner_id = $1 AND p.type = $2 AND p.lower_name = $3",
    )
    .bind(owner)
    .bind(kind)
    .bind(lower_name)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Inserts a package. A name the owner has for the type is [`StoreError::Conflict`].
pub async fn insert_package(
    tx: &mut WriteTx,
    owner: UserId,
    kind: &str,
    name: &str,
    lower_name: &str,
    now: Timestamp,
) -> Result<PackageId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO packages (owner_id, type, name, lower_name, created_at) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(owner)
    .bind(kind)
    .bind(name)
    .bind(lower_name)
    .bind(now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// Links a package to a repository, or removes the link.
pub async fn set_package_repository(
    tx: &mut WriteTx,
    id: PackageId,
    repository: Option<RepoId>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE packages SET repository_id = $2 WHERE id = $1")
        .bind(id)
        .bind(repository)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes a package with its versions, files and properties (the blobs stay until the cleanup).
pub async fn delete_package(tx: &mut WriteTx, id: PackageId) -> Result<(), StoreError> {
    sqlx::query(
        "DELETE FROM package_properties WHERE (ref_type = 'file' AND ref_id IN (SELECT f.id FROM package_files f \
         JOIN package_versions v ON v.id = f.version_id WHERE v.package_id = $1)) \
         OR (ref_type = 'version' AND ref_id IN (SELECT v.id FROM package_versions v WHERE v.package_id = $1)) \
         OR (ref_type = 'package' AND ref_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    // Explicit, so the rows go even where the cascade is not enforced.
    sqlx::query(
        "DELETE FROM package_files WHERE version_id IN (SELECT id FROM package_versions WHERE package_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM package_uploads WHERE package_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM package_versions WHERE package_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM packages WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// A package of an owner with its newest version, for lists.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PackageEntry {
    /// The id.
    pub id: PackageId,
    /// The owner.
    pub owner_id: UserId,
    /// The owner's name.
    pub owner_name: String,
    /// The type name.
    #[sqlx(rename = "type")]
    pub kind: String,
    /// The name.
    pub name: String,
    /// The lowercase name (the keyset position).
    pub lower_name: String,
    /// The linked repository.
    pub repository_id: Option<RepoId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// How many public versions it has.
    pub version_count: i64,
    /// The newest public version; `None` while it has none.
    pub latest_version: Option<String>,
}

/// Which packages [`list_packages`] returns.
#[derive(Clone, Copy, Debug)]
pub struct ListPackages<'a> {
    /// The owner.
    pub owner: UserId,
    /// Only this type.
    pub kind: Option<&'a str>,
    /// Only names containing this lowercase text.
    pub query: Option<&'a str>,
    /// Only packages linked to this repository.
    pub repository: Option<RepoId>,
    /// After this lowercase name and id.
    pub after: Option<(&'a str, i64)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The packages of an owner by name; internal versions are not counted.
pub async fn list_packages<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: ListPackages<'_>,
) -> Result<Vec<PackageEntry>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT p.id, p.owner_id, (SELECT u.name FROM users u WHERE u.id = p.owner_id) AS owner_name, \
         p.type, p.name, p.lower_name, p.repository_id, p.created_at, \
         (SELECT COUNT(*) FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0) AS version_count, \
         (SELECT v.version FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0 \
          ORDER BY v.created_at DESC, v.id DESC LIMIT 1) AS latest_version \
         FROM packages p WHERE p.owner_id = ",
    );
    query.push_bind(filter.owner);
    if let Some(kind) = filter.kind {
        query.push(" AND p.type = ").push_bind(kind.to_owned());
    }
    if let Some(text) = filter.query {
        query
            .push(" AND instr(p.lower_name, ")
            .push_bind(text.to_owned())
            .push(") > 0");
    }
    if let Some(repo) = filter.repository {
        query.push(" AND p.repository_id = ").push_bind(repo);
    }
    // Packages that consist of internal versions only (an upload that never became an image) stay hidden.
    query.push(
        " AND EXISTS (SELECT 1 FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0)",
    );
    if let Some((name, id)) = filter.after {
        query
            .push(" AND (p.lower_name > ")
            .push_bind(name.to_owned())
            .push(" OR (p.lower_name = ")
            .push_bind(name.to_owned())
            .push(" AND p.id > ")
            .push_bind(id)
            .push("))");
    }
    query
        .push(" ORDER BY p.lower_name, p.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The packages of all owners a list shows, by name: used for the container catalog.
#[derive(Clone, Copy, Debug)]
pub struct CatalogFilter<'a> {
    /// Only this type.
    pub kind: &'a str,
    /// Only owners the actor sees: `None` every owner, `Some((viewer, member))`.
    pub visible: Visible,
    /// After this `owner/name` (lowercase) and id.
    pub after: Option<(&'a str, i64)>,
    /// At most this many rows.
    pub limit: u32,
}

/// Which owners a catalog may show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visible {
    /// All owners.
    All,
    /// Owners of public visibility only.
    Public,
    /// Public and limited owners and the organizations of which the user is a member.
    SignedIn(UserId),
}

/// The packages of a type over all visible owners, ordered by `owner/name`.
pub async fn catalog<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: CatalogFilter<'_>,
) -> Result<Vec<PackageEntry>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT p.id, p.owner_id, o.name AS owner_name, p.type, p.name, \
         (o.lower_name || '/' || p.lower_name) AS lower_name, p.repository_id, p.created_at, \
         (SELECT COUNT(*) FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0) AS version_count, \
         (SELECT v.version FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0 \
          ORDER BY v.created_at DESC, v.id DESC LIMIT 1) AS latest_version \
         FROM packages p JOIN users o ON o.id = p.owner_id WHERE p.type = ",
    );
    query.push_bind(filter.kind.to_owned());
    query.push(" AND o.state = 'active'");
    match filter.visible {
        Visible::All => {}
        Visible::Public => {
            query.push(" AND o.visibility = 'public'");
        }
        Visible::SignedIn(user) => {
            query
                .push(" AND (o.visibility <> 'private' OR o.id = ")
                .push_bind(user)
                .push(
                    " OR EXISTS (SELECT 1 FROM team_members m JOIN teams t ON t.id = m.team_id \
                     WHERE t.organization_id = o.id AND m.user_id = ",
                )
                .push_bind(user)
                .push("))");
        }
    }
    query.push(
        " AND EXISTS (SELECT 1 FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0)",
    );
    if let Some((name, id)) = filter.after {
        query
            .push(" AND ((o.lower_name || '/' || p.lower_name) > ")
            .push_bind(name.to_owned())
            .push(" OR ((o.lower_name || '/' || p.lower_name) = ")
            .push_bind(name.to_owned())
            .push(" AND p.id > ")
            .push_bind(id)
            .push("))");
    }
    query
        .push(" ORDER BY (o.lower_name || '/' || p.lower_name), p.id LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Versions

/// A version as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct VersionRow {
    /// The id.
    pub id: PackageVersionId,
    /// The package.
    pub package_id: PackageId,
    /// The version as given.
    pub version: String,
    /// The version in lowercase.
    pub lower_version: String,
    /// Who published it.
    pub creator_id: Option<UserId>,
    /// An internal version is never listed.
    pub is_internal: bool,
    /// The metadata of the format as JSON.
    pub metadata: String,
    /// How often a file was downloaded.
    pub download_count: i64,
    /// Creation time.
    pub created_at: Timestamp,
}

/// A new version for [`insert_version`].
#[derive(Clone, Copy, Debug)]
pub struct NewVersion<'a> {
    /// The package.
    pub package: PackageId,
    /// The version.
    pub version: &'a str,
    /// The lowercase version.
    pub lower_version: &'a str,
    /// The publisher.
    pub creator: Option<UserId>,
    /// An internal version.
    pub internal: bool,
    /// The metadata as JSON text.
    pub metadata: &'a str,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a version. A version the package has is [`StoreError::Conflict`].
pub async fn insert_version(
    tx: &mut WriteTx,
    version: &NewVersion<'_>,
) -> Result<PackageVersionId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO package_versions (package_id, version, lower_version, creator_id, is_internal, metadata, \
         created_at) VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(version.package)
    .bind(version.version)
    .bind(version.lower_version)
    .bind(version.creator)
    .bind(version.internal)
    .bind(version.metadata)
    .bind(version.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The version `id`.
pub async fn get_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: PackageVersionId,
) -> Result<Option<VersionRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT v.id, v.package_id, v.version, v.lower_version, v.creator_id, v.is_internal, \
         v.metadata, v.download_count, v.created_at FROM package_versions v WHERE v.id = $1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The version of a package by lowercase version.
pub async fn find_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    lower_version: &str,
) -> Result<Option<VersionRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT v.id, v.package_id, v.version, v.lower_version, v.creator_id, v.is_internal, \
         v.metadata, v.download_count, v.created_at FROM package_versions v \
         WHERE v.package_id = $1 AND v.lower_version = $2",
    )
    .bind(package)
    .bind(lower_version)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// The newest public version of a package.
pub async fn latest_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
) -> Result<Option<VersionRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT v.id, v.package_id, v.version, v.lower_version, v.creator_id, v.is_internal, \
         v.metadata, v.download_count, v.created_at FROM package_versions v \
         WHERE v.package_id = $1 AND v.is_internal = 0 ORDER BY v.created_at DESC, v.id DESC LIMIT 1",
    )
    .bind(package)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Replaces the metadata of a version.
pub async fn set_version_metadata(
    tx: &mut WriteTx,
    id: PackageVersionId,
    metadata: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE package_versions SET metadata = $2 WHERE id = $1")
        .bind(id)
        .bind(metadata)
        .execute(tx)
        .await?;
    Ok(())
}

/// Counts one download of a version.
pub async fn count_download(tx: &mut WriteTx, id: PackageVersionId) -> Result<(), StoreError> {
    sqlx::query("UPDATE package_versions SET download_count = download_count + 1 WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes a version with its files and properties (the blobs stay until the cleanup).
pub async fn delete_version(tx: &mut WriteTx, id: PackageVersionId) -> Result<(), StoreError> {
    sqlx::query(
        "DELETE FROM package_properties WHERE (ref_type = 'file' AND ref_id IN \
         (SELECT f.id FROM package_files f WHERE f.version_id = $1)) \
         OR (ref_type = 'version' AND ref_id = $1)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM package_files WHERE version_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM package_versions WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// How many public versions a package has.
pub async fn count_public_versions<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
) -> Result<i64, StoreError> {
    let n =
        sqlx::query_scalar("SELECT COUNT(*) FROM package_versions WHERE package_id = $1 AND is_internal = 0")
            .bind(package)
            .fetch_one(executor)
            .await?;
    Ok(n)
}

/// A public version with its package and owner, for lists and details.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct VersionEntry {
    /// The id.
    pub id: PackageVersionId,
    /// The package.
    pub package_id: PackageId,
    /// The owner.
    pub owner_id: UserId,
    /// The owner's name.
    pub owner_name: String,
    /// The type name.
    #[sqlx(rename = "type")]
    pub kind: String,
    /// The package name.
    pub name: String,
    /// The linked repository.
    pub repository_id: Option<RepoId>,
    /// The version.
    pub version: String,
    /// The publisher.
    pub creator_id: Option<UserId>,
    /// The publisher's name.
    pub creator_name: Option<String>,
    /// The metadata as JSON text.
    pub metadata: String,
    /// How often a file was downloaded.
    pub download_count: i64,
    /// The total size of the files in bytes.
    pub size: i64,
    /// Creation time.
    pub created_at: Timestamp,
}

const ENTRY_SELECT: &str = "SELECT v.id, v.package_id, p.owner_id, o.name AS owner_name, p.type, p.name, \
     p.repository_id, v.version, v.creator_id, (SELECT c.name FROM users c WHERE c.id = v.creator_id) AS creator_name, \
     v.metadata, v.download_count, \
     COALESCE((SELECT SUM(b.size) FROM package_files f JOIN package_blobs b ON b.id = f.blob_id \
      WHERE f.version_id = v.id), 0) AS size, v.created_at \
     FROM package_versions v JOIN packages p ON p.id = v.package_id JOIN users o ON o.id = p.owner_id";

/// Which versions [`list_versions`] returns.
#[derive(Clone, Copy, Debug)]
pub struct ListVersions<'a> {
    /// The owner.
    pub owner: UserId,
    /// Only this type.
    pub kind: Option<&'a str>,
    /// Only this package (lowercase name; needs `kind`).
    pub package: Option<&'a str>,
    /// Only names containing this lowercase text.
    pub query: Option<&'a str>,
    /// Only versions of packages linked to this repository.
    pub repository: Option<RepoId>,
    /// After this `(created_at, id)`.
    pub after: Option<(Timestamp, i64)>,
    /// At most this many rows.
    pub limit: u32,
}

/// The public versions of an owner, newest first.
pub async fn list_versions<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    filter: ListVersions<'_>,
) -> Result<Vec<VersionEntry>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(ENTRY_SELECT);
    query.push(" WHERE p.owner_id = ").push_bind(filter.owner);
    query.push(" AND v.is_internal = 0");
    if let Some(kind) = filter.kind {
        query.push(" AND p.type = ").push_bind(kind.to_owned());
    }
    if let Some(name) = filter.package {
        query.push(" AND p.lower_name = ").push_bind(name.to_owned());
    }
    if let Some(text) = filter.query {
        query
            .push(" AND instr(p.lower_name, ")
            .push_bind(text.to_owned())
            .push(") > 0");
    }
    if let Some(repo) = filter.repository {
        query.push(" AND p.repository_id = ").push_bind(repo);
    }
    if let Some((created, id)) = filter.after {
        query
            .push(" AND (v.created_at < ")
            .push_bind(created)
            .push(" OR (v.created_at = ")
            .push_bind(created)
            .push(" AND v.id < ")
            .push_bind(id)
            .push("))");
    }
    query
        .push(" ORDER BY v.created_at DESC, v.id DESC LIMIT ")
        .push_bind(i64::from(filter.limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The version `id` as an entry.
pub async fn get_entry<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: PackageVersionId,
) -> Result<Option<VersionEntry>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(ENTRY_SELECT);
    query.push(" WHERE v.id = ").push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// All versions of a package, newest first, for the cleanup rules: id, version, creation time.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CleanupCandidate {
    /// The version.
    pub id: PackageVersionId,
    /// The package.
    pub package_id: PackageId,
    /// The package name.
    pub name: String,
    /// The version text.
    pub version: String,
    /// Creation time.
    pub created_at: Timestamp,
}

/// The public versions of one type of an owner, grouped by package then newest first; at most `limit`.
pub async fn cleanup_candidates<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
    kind: &str,
    limit: u32,
) -> Result<Vec<CleanupCandidate>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT v.id, v.package_id, p.name, v.version, v.created_at FROM package_versions v \
         JOIN packages p ON p.id = v.package_id WHERE p.owner_id = $1 AND p.type = $2 AND v.is_internal = 0 \
         ORDER BY v.package_id, v.created_at DESC, v.id DESC LIMIT $3",
    )
    .bind(owner)
    .bind(kind)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------
// Files

/// A file with its blob.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct FileRow {
    /// The id.
    pub id: PackageFileId,
    /// The version.
    pub version_id: PackageVersionId,
    /// The blob.
    pub blob_id: PackageBlobId,
    /// The name.
    pub name: String,
    /// The lowercase name.
    pub lower_name: String,
    /// The composite key.
    pub composite_key: String,
    /// The media type.
    pub content_type: String,
    /// Whether it is the lead file.
    pub is_lead: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// The blob's SHA-256.
    pub sha256: String,
    /// The size of the content.
    pub size: i64,
    /// The blob's MD5.
    pub md5: String,
    /// The blob's SHA-1.
    pub sha1: String,
    /// The blob's SHA-512.
    pub sha512: String,
}

const FILE_SELECT: &str = "SELECT f.id, f.version_id, f.blob_id, f.name, f.lower_name, f.composite_key, \
     f.content_type, f.is_lead, f.created_at, b.sha256, b.size, b.md5, b.sha1, b.sha512 \
     FROM package_files f JOIN package_blobs b ON b.id = f.blob_id";

/// A new file for [`insert_file`].
#[derive(Clone, Copy, Debug)]
pub struct NewFile<'a> {
    /// The version.
    pub version: PackageVersionId,
    /// The blob.
    pub blob: PackageBlobId,
    /// The name.
    pub name: &'a str,
    /// The lowercase name.
    pub lower_name: &'a str,
    /// The composite key.
    pub composite_key: &'a str,
    /// The media type.
    pub content_type: &'a str,
    /// The lead file.
    pub is_lead: bool,
    /// Creation time.
    pub now: Timestamp,
}

/// Inserts a file. A name that the version has with the composite key is [`StoreError::Conflict`].
pub async fn insert_file(tx: &mut WriteTx, file: &NewFile<'_>) -> Result<PackageFileId, StoreError> {
    let id = sqlx::query_scalar(
        "INSERT INTO package_files (version_id, blob_id, name, lower_name, composite_key, content_type, \
         is_lead, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(file.version)
    .bind(file.blob)
    .bind(file.name)
    .bind(file.lower_name)
    .bind(file.composite_key)
    .bind(file.content_type)
    .bind(file.is_lead)
    .bind(file.now)
    .fetch_one(tx)
    .await?;
    Ok(id)
}

/// The file of a version by lowercase name and composite key.
pub async fn find_file<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    version: PackageVersionId,
    lower_name: &str,
    composite_key: &str,
) -> Result<Option<FileRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(FILE_SELECT);
    query
        .push(" WHERE f.version_id = ")
        .push_bind(version)
        .push(" AND f.lower_name = ")
        .push_bind(lower_name.to_owned())
        .push(" AND f.composite_key = ")
        .push_bind(composite_key.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The first file of a package (any version, newest first) with this lowercase name and composite key:
/// a container manifest or blob by digest.
pub async fn find_package_file<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    lower_name: &str,
    composite_key: &str,
) -> Result<Option<FileRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(FILE_SELECT);
    query
        .push(" JOIN package_versions v ON v.id = f.version_id WHERE v.package_id = ")
        .push_bind(package)
        .push(" AND f.lower_name = ")
        .push_bind(lower_name.to_owned())
        .push(" AND f.composite_key = ")
        .push_bind(composite_key.to_owned())
        .push(" ORDER BY f.id DESC LIMIT 1");
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The file `id`.
pub async fn get_file<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    id: PackageFileId,
) -> Result<Option<FileRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(FILE_SELECT);
    query.push(" WHERE f.id = ").push_bind(id);
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// The files of a version by name; at most `limit`.
pub async fn list_files<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    version: PackageVersionId,
    limit: u32,
) -> Result<Vec<FileRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(FILE_SELECT);
    query
        .push(" WHERE f.version_id = ")
        .push_bind(version)
        .push(" ORDER BY f.lower_name, f.composite_key, f.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// Deletes a file and its properties; the blob stays until the cleanup.
pub async fn delete_file(tx: &mut WriteTx, id: PackageFileId) -> Result<bool, StoreError> {
    sqlx::query("DELETE FROM package_properties WHERE ref_type = 'file' AND ref_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query("DELETE FROM package_files WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether a file of another version of the package, other than internal ones, uses the same blob: a
/// container blob is referenced by a manifest.
pub async fn blob_referenced_by_public_version<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    blob: PackageBlobId,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM package_files f JOIN package_versions v ON v.id = f.version_id \
         WHERE v.package_id = $1 AND v.is_internal = 0 AND f.blob_id = $2)",
    )
    .bind(package)
    .bind(blob)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// The sum of the sizes of the distinct blobs the files of an owner use, in bytes.
pub async fn owner_usage<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar(
        "SELECT COALESCE(SUM(b.size), 0) FROM package_blobs b WHERE b.id IN \
         (SELECT f.blob_id FROM package_files f JOIN package_versions v ON v.id = f.version_id \
          JOIN packages p ON p.id = v.package_id WHERE p.owner_id = $1)",
    )
    .bind(owner)
    .fetch_one(executor)
    .await?;
    Ok(n)
}

/// Whether the blob is used by a file of the owner (so adding it again costs no quota).
pub async fn owner_has_blob<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
    blob: PackageBlobId,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM package_files f JOIN package_versions v ON v.id = f.version_id \
         JOIN packages p ON p.id = v.package_id WHERE p.owner_id = $1 AND f.blob_id = $2)",
    )
    .bind(owner)
    .bind(blob)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// Internal files (container blobs of an image) older than `before` that no public version of their
/// package references; at most `limit`: `(file id)`.
pub async fn unreferenced_internal_files<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<PackageFileId>, StoreError> {
    let rows = sqlx::query_scalar(
        "SELECT f.id FROM package_files f JOIN package_versions v ON v.id = f.version_id \
         WHERE v.is_internal = 1 AND f.created_at <= $1 AND NOT EXISTS \
         (SELECT 1 FROM package_files g JOIN package_versions w ON w.id = g.version_id \
          WHERE w.package_id = v.package_id AND w.is_internal = 0 AND g.blob_id = f.blob_id) \
         ORDER BY f.id LIMIT $2",
    )
    .bind(before)
    .bind(i64::from(limit))
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------
// Properties

/// A named value of a package, version or file.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PropertyRow {
    /// The name.
    pub name: String,
    /// The value.
    pub value: String,
}

/// Sets a property (replacing a value of the same name).
pub async fn set_property(
    tx: &mut WriteTx,
    ref_type: &str,
    ref_id: i64,
    name: &str,
    value: &str,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM package_properties WHERE ref_type = $1 AND ref_id = $2 AND name = $3")
        .bind(ref_type)
        .bind(ref_id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO package_properties (ref_type, ref_id, name, value) VALUES ($1, $2, $3, $4)")
        .bind(ref_type)
        .bind(ref_id)
        .bind(name)
        .bind(value)
        .execute(tx)
        .await?;
    Ok(())
}

/// Removes a property; whether there was one.
pub async fn delete_property(
    tx: &mut WriteTx,
    ref_type: &str,
    ref_id: i64,
    name: &str,
) -> Result<bool, StoreError> {
    let done =
        sqlx::query("DELETE FROM package_properties WHERE ref_type = $1 AND ref_id = $2 AND name = $3")
            .bind(ref_type)
            .bind(ref_id)
            .bind(name)
            .execute(tx)
            .await?;
    Ok(done.rows_affected() > 0)
}

/// The properties of a package, version or file.
pub async fn properties<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    ref_type: &str,
    ref_id: i64,
) -> Result<Vec<PropertyRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT name, value FROM package_properties WHERE ref_type = $1 AND ref_id = $2 ORDER BY name, id",
    )
    .bind(ref_type)
    .bind(ref_id)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

/// The files of a package with the property `name` = `value` (a referrer's subject).
pub async fn files_with_property<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    name: &str,
    value: &str,
    composite_key: &str,
    limit: u32,
) -> Result<Vec<FileRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(FILE_SELECT);
    query
        .push(" JOIN package_versions v ON v.id = f.version_id WHERE v.package_id = ")
        .push_bind(package)
        .push(" AND f.composite_key = ")
        .push_bind(composite_key.to_owned())
        .push(
            " AND EXISTS (SELECT 1 FROM package_properties q WHERE q.ref_type = 'file' AND q.ref_id = f.id \
             AND q.name = ",
        )
        .push_bind(name.to_owned())
        .push(" AND q.value = ")
        .push_bind(value.to_owned())
        .push(") ORDER BY f.id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Tags of container images

/// The public versions of a package whose version has no `:` (the tags of an image), by name, after
/// `after`; at most `limit`.
pub async fn tag_versions<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<VersionRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT v.id, v.package_id, v.version, v.lower_version, v.creator_id, v.is_internal, \
         v.metadata, v.download_count, v.created_at FROM package_versions v WHERE v.package_id = ",
    );
    query.push_bind(package);
    query.push(" AND v.is_internal = 0 AND instr(v.version, ':') = 0");
    if let Some(last) = after {
        query.push(" AND v.version > ").push_bind(last.to_owned());
    }
    query
        .push(" ORDER BY v.version LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// The versions of a package that hold the manifest file `lower_name` (a digest): its tags and the
/// version named by the digest.
pub async fn versions_with_file<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    package: PackageId,
    lower_name: &str,
    composite_key: &str,
) -> Result<Vec<VersionRow>, StoreError> {
    let rows = sqlx::query_as(
        "SELECT v.id, v.package_id, v.version, v.lower_version, v.creator_id, v.is_internal, \
         v.metadata, v.download_count, v.created_at FROM package_versions v WHERE v.package_id = $1 \
         AND EXISTS (SELECT 1 FROM package_files f WHERE f.version_id = v.id AND f.lower_name = $2 \
         AND f.composite_key = $3) ORDER BY v.id",
    )
    .bind(package)
    .bind(lower_name)
    .bind(composite_key)
    .fetch_all(executor)
    .await?;
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------
// Owner settings and cleanup rules

/// The quota of an owner in bytes; 0 for no limit (also for an owner without a row).
pub async fn quota<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
) -> Result<i64, StoreError> {
    let n = sqlx::query_scalar("SELECT quota_bytes FROM package_owner_settings WHERE owner_id = $1")
        .bind(owner)
        .fetch_optional(executor)
        .await?;
    Ok(n.unwrap_or(0))
}

/// Sets the quota of an owner.
pub async fn set_quota(
    tx: &mut WriteTx,
    owner: UserId,
    quota_bytes: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO package_owner_settings (owner_id, quota_bytes, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (owner_id) DO UPDATE SET quota_bytes = excluded.quota_bytes, updated_at = excluded.updated_at",
    )
    .bind(owner)
    .bind(quota_bytes)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// A cleanup rule as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RuleRow {
    /// The id.
    pub id: i64,
    /// The owner.
    pub owner_id: UserId,
    /// The package type the rule applies to.
    #[sqlx(rename = "type")]
    pub kind: String,
    /// Whether the job applies it.
    pub enabled: bool,
    /// Keep the newest this many versions of each package; 0: no such limit.
    pub keep_count: i64,
    /// Keep versions matching this glob.
    pub keep_pattern: String,
    /// Remove versions older than this many days; 0: any age.
    pub remove_days: i64,
    /// Remove only versions matching this glob; empty: any.
    pub remove_pattern: String,
    /// Match the patterns against `name:version`.
    pub match_full_name: bool,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

const RULE_SELECT: &str = "SELECT id, owner_id, type, enabled, keep_count, keep_pattern, remove_days, \
     remove_pattern, match_full_name, created_at, updated_at FROM package_cleanup_rules";

/// The fields of a rule for [`upsert_rule`].
#[derive(Clone, Copy, Debug)]
pub struct RuleFields<'a> {
    /// Whether the job applies it.
    pub enabled: bool,
    /// See [`RuleRow::keep_count`].
    pub keep_count: i64,
    /// See [`RuleRow::keep_pattern`].
    pub keep_pattern: &'a str,
    /// See [`RuleRow::remove_days`].
    pub remove_days: i64,
    /// See [`RuleRow::remove_pattern`].
    pub remove_pattern: &'a str,
    /// See [`RuleRow::match_full_name`].
    pub match_full_name: bool,
}

/// Makes or replaces the rule of an owner and type.
pub async fn upsert_rule(
    tx: &mut WriteTx,
    owner: UserId,
    kind: &str,
    rule: &RuleFields<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO package_cleanup_rules (owner_id, type, enabled, keep_count, keep_pattern, remove_days, \
         remove_pattern, match_full_name, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) \
         ON CONFLICT (owner_id, type) DO UPDATE SET enabled = excluded.enabled, keep_count = excluded.keep_count, \
         keep_pattern = excluded.keep_pattern, remove_days = excluded.remove_days, \
         remove_pattern = excluded.remove_pattern, match_full_name = excluded.match_full_name, \
         updated_at = excluded.updated_at",
    )
    .bind(owner)
    .bind(kind)
    .bind(rule.enabled)
    .bind(rule.keep_count)
    .bind(rule.keep_pattern)
    .bind(rule.remove_days)
    .bind(rule.remove_pattern)
    .bind(rule.match_full_name)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// Deletes the rule of an owner and type; returns whether there was one.
pub async fn delete_rule(tx: &mut WriteTx, owner: UserId, kind: &str) -> Result<bool, StoreError> {
    let done = sqlx::query("DELETE FROM package_cleanup_rules WHERE owner_id = $1 AND type = $2")
        .bind(owner)
        .bind(kind)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The rules of an owner by type.
pub async fn list_rules<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    owner: UserId,
) -> Result<Vec<RuleRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(RULE_SELECT);
    query
        .push(" WHERE owner_id = ")
        .push_bind(owner)
        .push(" ORDER BY type");
    Ok(query.build_query_as().fetch_all(executor).await?)
}

/// All enabled rules, by owner and type; at most `limit`.
pub async fn enabled_rules<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    limit: u32,
) -> Result<Vec<RuleRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(RULE_SELECT);
    query
        .push(" WHERE enabled = 1 ORDER BY owner_id, type LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Upload sessions (container registry)

/// An upload session as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UploadRow {
    /// The id.
    pub id: i64,
    /// The public name in URLs.
    pub uuid: String,
    /// The package (image) it belongs to.
    pub package_id: PackageId,
    /// Who started it.
    pub creator_id: Option<UserId>,
    /// The staged file.
    pub staging: String,
    /// The bytes in it.
    pub size: i64,
    /// When it started.
    pub created_at: Timestamp,
    /// When bytes arrived last.
    pub updated_at: Timestamp,
}

const UPLOAD_SELECT: &str =
    "SELECT id, uuid, package_id, creator_id, staging, size, created_at, updated_at FROM package_uploads";

/// Starts an upload session.
pub async fn insert_upload(
    tx: &mut WriteTx,
    uuid: &str,
    package: PackageId,
    creator: Option<UserId>,
    staging: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO package_uploads (uuid, package_id, creator_id, staging, size, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 0, $5, $5)",
    )
    .bind(uuid)
    .bind(package)
    .bind(creator)
    .bind(staging)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(())
}

/// The upload session with this name.
pub async fn get_upload<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    uuid: &str,
) -> Result<Option<UploadRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(UPLOAD_SELECT);
    query.push(" WHERE uuid = ").push_bind(uuid.to_owned());
    Ok(query.build_query_as().fetch_optional(executor).await?)
}

/// Records how many bytes the staged file has.
pub async fn set_upload_size(tx: &mut WriteTx, id: i64, size: i64, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE package_uploads SET size = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(size)
        .bind(now)
        .execute(tx)
        .await?;
    Ok(())
}

/// Deletes an upload session.
pub async fn delete_upload(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM package_uploads WHERE id = $1")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// Sessions that got no bytes since `before`; at most `limit`.
pub async fn stale_uploads<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    before: Timestamp,
    limit: u32,
) -> Result<Vec<UploadRow>, StoreError> {
    let mut query = QueryBuilder::<Sqlite>::new(UPLOAD_SELECT);
    query
        .push(" WHERE updated_at <= ")
        .push_bind(before)
        .push(" ORDER BY id LIMIT ")
        .push_bind(i64::from(limit));
    Ok(query.build_query_as().fetch_all(executor).await?)
}

// ---------------------------------------------------------------------------------------------------
// Registry tokens

/// A registry token as stored.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct RegistryTokenRow {
    /// The user the token stands for; `None` with no access token: anonymous.
    pub user_id: Option<UserId>,
    /// The access token it was made from.
    pub access_token_id: Option<crate::ids::TokenId>,
    /// When it stops working.
    pub expires_at: Timestamp,
}

/// Stores a registry token by the hash of its value.
pub async fn insert_registry_token(
    tx: &mut WriteTx,
    hash: &str,
    user: Option<UserId>,
    access_token: Option<crate::ids::TokenId>,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO registry_tokens (token_hash, user_id, access_token_id, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(hash)
    .bind(user)
    .bind(access_token)
    .bind(now)
    .bind(expires_at)
    .execute(tx)
    .await?;
    Ok(())
}

/// The registry token with this hash.
pub async fn find_registry_token<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    hash: &str,
) -> Result<Option<RegistryTokenRow>, StoreError> {
    let row = sqlx::query_as(
        "SELECT user_id, access_token_id, expires_at FROM registry_tokens WHERE token_hash = $1",
    )
    .bind(hash)
    .fetch_optional(executor)
    .await?;
    Ok(row)
}

/// Deletes the registry tokens that expired before `now`; returns how many.
pub async fn delete_expired_registry_tokens(tx: &mut WriteTx, now: Timestamp) -> Result<u64, StoreError> {
    let done = sqlx::query("DELETE FROM registry_tokens WHERE expires_at < $1")
        .bind(now)
        .execute(tx)
        .await?;
    Ok(done.rows_affected())
}

// ---------------------------------------------------------------------------------------------------
// Who may write

/// Whether `user` may write the packages of the organization `org`: an owner, or a member of a team with
/// the role `write`, `admin` or `owner`.
pub async fn org_writer<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    org: UserId,
    user: UserId,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM team_members m JOIN teams t ON t.id = m.team_id \
         WHERE t.organization_id = $1 AND m.user_id = $2 AND t.role IN ('write', 'admin', 'owner'))",
    )
    .bind(org)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// Whether `user` is a member of a team of the organization `org`.
pub async fn org_member<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    org: UserId,
    user: UserId,
) -> Result<bool, StoreError> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM team_members m JOIN teams t ON t.id = m.team_id \
         WHERE t.organization_id = $1 AND m.user_id = $2)",
    )
    .bind(org)
    .bind(user)
    .fetch_one(executor)
    .await?;
    Ok(found)
}

/// Deletes packages that have no public version, no upload session and were made before `before`; their
/// internal versions and files go with them. Returns how many.
pub async fn delete_empty_packages(tx: &mut WriteTx, before: Timestamp) -> Result<u64, StoreError> {
    let ids: Vec<PackageId> = sqlx::query_scalar(
        "SELECT p.id FROM packages p WHERE p.created_at <= $1 \
         AND NOT EXISTS (SELECT 1 FROM package_versions v WHERE v.package_id = p.id AND v.is_internal = 0) \
         AND NOT EXISTS (SELECT 1 FROM package_uploads u WHERE u.package_id = p.id) \
         AND NOT EXISTS (SELECT 1 FROM package_versions v JOIN package_files f ON f.version_id = v.id \
                         WHERE v.package_id = p.id AND f.created_at > $1) LIMIT 500",
    )
    .bind(before)
    .fetch_all(&mut *tx)
    .await?;
    for id in &ids {
        delete_package(tx, *id).await?;
    }
    Ok(ids.len() as u64)
}
