-- Git LFS file locks (E19.3). A lock names a path of a repository and its holder; at most one lock per path.
-- Deleting the repository or the holder's account deletes the lock. Forward-only and in the portable subset
-- of docs/dev/database.md.
CREATE TABLE lfs_locks (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The path as git writes it: slashes, no leading slash.
    path          TEXT    NOT NULL,
    owner_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    -- The reference the client named when it locked; may be empty.
    ref_name      TEXT    NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX lfs_locks_path ON lfs_locks (repository_id, path);
