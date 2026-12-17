-- The container registry (E23.2): upload sessions and registry bearer tokens. Forward-only and in the
-- portable subset of docs/dev/database.md.
--
-- A blob upload (`POST /v2/{name}/blobs/uploads/`) is a row plus a staged file in the object store's
-- staging area; the row names the staged file and how many bytes arrived. `PUT ...?digest=` finishes it
-- (the staged file becomes an object and a `package_files` row of the image's internal version) and
-- deletes the row; the job `packages.cleanup` removes sessions nobody finished.
CREATE TABLE package_uploads (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- The public name in URLs: a random version 4 UUID, lowercase.
    uuid       TEXT    NOT NULL,
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    creator_id INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- The staged file (a path from the object store's `staging_path`) and the bytes in it.
    staging    TEXT    NOT NULL,
    size       INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX package_uploads_uuid ON package_uploads (uuid);
CREATE INDEX package_uploads_package ON package_uploads (package_id);
CREATE INDEX package_uploads_creator ON package_uploads (creator_id);
CREATE INDEX package_uploads_updated ON package_uploads (updated_at);

-- Short-lived bearer tokens of the registry (`GET /v2/token`, Docker's token authentication). The value is
-- random and only its SHA-256 is stored. The token stands for the credentials it was made from: the user
-- (a password login) or the access token (so its scopes and restrictions apply); both NULL is an
-- anonymous token.
CREATE TABLE registry_tokens (
    id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    token_hash      TEXT    NOT NULL,
    user_id         INTEGER REFERENCES users (id) ON DELETE CASCADE,
    access_token_id INTEGER REFERENCES access_tokens (id) ON DELETE CASCADE,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL
);

CREATE UNIQUE INDEX registry_tokens_hash ON registry_tokens (token_hash);
CREATE INDEX registry_tokens_user ON registry_tokens (user_id);
CREATE INDEX registry_tokens_access_token ON registry_tokens (access_token_id);
CREATE INDEX registry_tokens_expires ON registry_tokens (expires_at);
