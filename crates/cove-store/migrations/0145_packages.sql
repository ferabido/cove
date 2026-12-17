-- Packages (E23.1): the registry framework. Packages, their versions and files, and the blobs the files
-- share. Forward-only and in the portable subset of docs/dev/database.md.
--
-- The model is Gitea's (`models/packages`, MIT, see THIRD-PARTY-NOTICES.md): a package belongs to an owner
-- (a user or an organization, both rows of `users`) and has a type (`generic`, `container`, ...) and a
-- name; a version of it has a version string; a version has files; a file points to a blob. The bytes of a
-- blob live in the object store of the attachments (the directory `attachments/` of the data directory,
-- content addressed by `sha256`), so two files with the same content share one object and one row here.
-- A blob row is made when the first file uses it and is deleted, with its object, by the cleanup job
-- `packages.cleanup` when no file uses it any more (`cove_core::packages`).
CREATE TABLE package_blobs (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- SHA-256 of the content, lowercase hexadecimal: the key of the object in the object store.
    sha256     TEXT    NOT NULL,
    size       INTEGER NOT NULL CHECK (size >= 0),
    -- The other digests Gitea's API shows and the formats of M46 ask for, lowercase hexadecimal.
    md5        TEXT    NOT NULL,
    sha1       TEXT    NOT NULL,
    sha512     TEXT    NOT NULL,
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX package_blobs_sha256 ON package_blobs (sha256);

CREATE TABLE packages (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- A user or an organization; its packages go with it.
    owner_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Gitea's type name in lowercase: generic, container, npm, cargo, ...
    type          TEXT    NOT NULL,
    name          TEXT    NOT NULL,
    lower_name    TEXT    NOT NULL,
    -- The repository the package is linked to (the same owner); the link is lost with the repository.
    repository_id INTEGER REFERENCES repositories (id) ON DELETE SET NULL,
    created_at    INTEGER NOT NULL
);

-- One package per owner, type and (case-insensitive) name; also the index of the owner's lists.
CREATE UNIQUE INDEX packages_owner_name ON packages (owner_id, type, lower_name);
CREATE INDEX packages_repository ON packages (repository_id);

CREATE TABLE package_versions (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    package_id     INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    version        TEXT    NOT NULL,
    lower_version  TEXT    NOT NULL,
    -- Who published it; NULL: the server, or an account that is gone.
    creator_id     INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- 1: a version the registry keeps for itself (the uploaded blobs of a container image); never listed.
    is_internal    INTEGER NOT NULL DEFAULT 0 CHECK (is_internal IN (0, 1)),
    -- Metadata of the format as JSON (a container manifest summary, ...).
    metadata       TEXT    NOT NULL DEFAULT '{}',
    download_count INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL
);

CREATE UNIQUE INDEX package_versions_version ON package_versions (package_id, lower_version);
-- The newest versions of a package, and the lists of the owner by time.
CREATE INDEX package_versions_list ON package_versions (package_id, is_internal, created_at, id);
CREATE INDEX package_versions_creator ON package_versions (creator_id);

CREATE TABLE package_files (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    version_id    INTEGER NOT NULL REFERENCES package_versions (id) ON DELETE CASCADE,
    blob_id       INTEGER NOT NULL REFERENCES package_blobs (id) ON DELETE RESTRICT,
    name          TEXT    NOT NULL,
    lower_name    TEXT    NOT NULL,
    -- Tells apart files of one name that a format keeps side by side (`_manifest` and `_blob` of a
    -- container image); empty for formats that have no such thing.
    composite_key TEXT    NOT NULL DEFAULT '',
    content_type  TEXT    NOT NULL DEFAULT '',
    -- 1: the file the client installs (Gitea's `is_lead`).
    is_lead       INTEGER NOT NULL DEFAULT 0 CHECK (is_lead IN (0, 1)),
    created_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX package_files_name ON package_files (version_id, lower_name, composite_key);
-- Does any file still use this blob? And which files hold a container blob or manifest by digest?
CREATE INDEX package_files_blob ON package_files (blob_id);
CREATE INDEX package_files_lookup ON package_files (lower_name, composite_key);

-- Named values of a package, a version or a file (Gitea's `package_property`): the digest of a container
-- manifest, the `subject` of a referrer, ...
CREATE TABLE package_properties (
    id       INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    ref_type TEXT    NOT NULL CHECK (ref_type IN ('package', 'version', 'file')),
    ref_id   INTEGER NOT NULL,
    name     TEXT    NOT NULL,
    value    TEXT    NOT NULL
);

CREATE INDEX package_properties_ref ON package_properties (ref_type, ref_id, name);
CREATE INDEX package_properties_value ON package_properties (ref_type, name, value);
