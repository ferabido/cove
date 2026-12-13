-- Repository settings (E05.6): the website, the archive flag and the redirects of old repository names.
-- Forward-only and in the portable subset of docs/dev/database.md.

-- A URL with more about the repository (http or https); empty when not given.
ALTER TABLE repositories ADD COLUMN website TEXT NOT NULL DEFAULT '';
-- An archived repository is read-only (the access check refuses every writing action).
ALTER TABLE repositories ADD COLUMN is_archived INTEGER NOT NULL DEFAULT 0 CHECK (is_archived IN (0, 1));
-- Unix milliseconds, UTC, of the last archiving; NULL while the repository is not archived.
ALTER TABLE repositories ADD COLUMN archived_at INTEGER;

-- Old names that still lead to a repository. Ported from Gitea (MIT), models/repo/redirect.go
-- (`repo_redirect`), see THIRD-PARTY-NOTICES.md. A rename leaves the old name here,
-- pointing at the repository by id, so a chain of renames resolves to the current name. A name is taken
-- back as soon as a repository gets it (created or renamed): the service deletes its row first.
--
-- `owner_id` is the owner under whose name the old name lived, not necessarily the repository's owner:
-- a transfer (M11) leaves the old owner's name here. A real repository always wins over a redirect of the
-- same name.
CREATE TABLE repository_redirects (
    id            INTEGER NOT NULL PRIMARY KEY,
    owner_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The old name in lowercase.
    lower_name    TEXT    NOT NULL,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC: when the name was left.
    created_at    INTEGER NOT NULL
);

-- One redirect per old name of an owner; also the index of the foreign key `owner_id`.
CREATE UNIQUE INDEX repository_redirects_owner_name ON repository_redirects (owner_id, lower_name);
-- The foreign key `repository_id` (deleting a repository deletes its redirects).
CREATE INDEX repository_redirects_repository ON repository_redirects (repository_id);
