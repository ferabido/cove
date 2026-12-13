-- Repositories (E05.1). Forward-only and in the portable subset of docs/dev/database.md.
--
-- A repository lives on disk at `repos/<2 hex>/<id>.git` (`cove_git::repo_path`): the path depends on the
-- id only, so a rename never moves a directory and no user input reaches the file system. AUTOINCREMENT
-- because the id names the directory and appears in events and token restrictions: it is never reused.
--
-- The owner is a user until organizations arrive (M10). Gitea keeps users and organizations in one table;
-- if M10 does the same, `owner_id` keeps referencing `users`, otherwise it moves to a common owner table.
-- Names are unique per owner without regard to case: the service stores the lowercase form in `lower_name`.
--
-- `access_token_repositories.repository_id` (0003) gets no foreign key to this table: SQLite cannot add
-- one to an existing table without rebuilding it (docs/dev/database.md, "Known gaps").
CREATE TABLE repositories (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    owner_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE RESTRICT,
    name           TEXT    NOT NULL,
    lower_name     TEXT    NOT NULL,
    -- Empty when not given.
    description    TEXT    NOT NULL,
    is_private     INTEGER NOT NULL CHECK (is_private IN (0, 1)),
    -- Short name of the branch HEAD points at (`main`).
    default_branch TEXT    NOT NULL,
    object_format  TEXT    NOT NULL CHECK (object_format IN ('sha1', 'sha256')),
    -- No references yet; kept up to date by the push handling (M03).
    is_empty       INTEGER NOT NULL CHECK (is_empty IN (0, 1)),
    -- Bytes of the object storage (loose objects and packs), as last measured.
    git_size       INTEGER NOT NULL,
    -- Unix milliseconds, UTC.
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
);

-- Unique names per owner; also the index of the foreign key `owner_id` and of the lists of one owner.
CREATE UNIQUE INDEX repositories_owner_name ON repositories (owner_id, lower_name);
-- Lists over all owners in name order (keyset pagination on `(lower_name, id)`).
CREATE INDEX repositories_name ON repositories (lower_name, id);
