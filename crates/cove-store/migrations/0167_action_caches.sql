-- Actions cache (E22.9): the entries `actions/cache` reserves, fills and reads. The content is one object of
-- the content-addressed store once the entry is committed. Forward-only and in the portable subset of
-- docs/dev/database.md.
CREATE TABLE action_caches (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Lower case, as the toolkit's lookup is.
    key           TEXT    NOT NULL,
    version       TEXT    NOT NULL,
    -- The size announced when it was reserved (committed: the real size).
    size          INTEGER NOT NULL DEFAULT 0,
    complete      INTEGER NOT NULL DEFAULT 0 CHECK (complete IN (0, 1)),
    blob_sha256   TEXT,
    -- The file the chunks are written into until the commit (a path of the object store's staging area).
    staging_path  TEXT,
    created_at    INTEGER NOT NULL,
    -- The last time it was written to or read.
    used_at       INTEGER NOT NULL
);
CREATE INDEX action_caches_by_lookup ON action_caches (repository_id, version, key);
CREATE INDEX action_caches_by_use ON action_caches (repository_id, used_at);
CREATE INDEX action_caches_by_blob ON action_caches (blob_sha256) WHERE blob_sha256 IS NOT NULL;
