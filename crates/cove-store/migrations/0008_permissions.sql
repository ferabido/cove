-- Permissions (E05.4): three visibilities instead of a private flag, and collaborators with a role.
-- Forward-only and in the portable subset of docs/dev/database.md.
--
-- `visibility` replaces `is_private`: `public` (everyone who may see anything on the instance), `internal`
-- (every signed-in user, never anonymous visitors) and `private` (the owner, collaborators and
-- administrators). The data is kept: private repositories stay private, the others become public.
-- Dropping a column is portable (SQLite 3.35, PostgreSQL); the CHECK of `is_private` belongs to that column
-- and goes with it.
ALTER TABLE repositories ADD COLUMN visibility TEXT NOT NULL DEFAULT 'private'
    CHECK (visibility IN ('public', 'internal', 'private'));

UPDATE repositories SET visibility = CASE WHEN is_private = 1 THEN 'private' ELSE 'public' END;

ALTER TABLE repositories DROP COLUMN is_private;

-- Lists of what anonymous and signed-in actors may see filter on it.
CREATE INDEX repositories_visibility ON repositories (visibility, lower_name, id);

-- The users who may work on a repository besides its owner, each with one role: `read`, `write` or
-- `admin` (the capabilities per unit follow from the role in `cove_core::repos::access`). The owner is
-- never a collaborator of their own repository (the service refuses it). Deleting the repository or the
-- user removes the row.
CREATE TABLE repository_collaborators (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role          TEXT    NOT NULL CHECK (role IN ('read', 'write', 'admin')),
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, user_id)
);

-- The foreign key `user_id`, and the repositories a user collaborates on (the list filter).
CREATE INDEX repository_collaborators_user ON repository_collaborators (user_id, repository_id);
