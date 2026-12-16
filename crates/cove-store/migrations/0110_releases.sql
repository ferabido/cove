-- Releases (E15.2): a named, described point of a repository, bound to a tag. Forward-only and in the
-- portable subset of docs/dev/database.md.
--
-- A release names its tag; the tag lives in git. A published release always has its tag (the service
-- creates it at `target` when it is new); a draft may name a tag that does not exist yet and gets it when
-- it is published. `target` is the branch or commit the tag is made at (empty: the default branch).
-- "Latest" is not stored: it is the newest published release that is no pre-release (cove_store::releases).
-- Files of a release are rows of `attachments` (migration 0111) with `release_id` set.
CREATE TABLE releases (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    tag_name      TEXT    NOT NULL,
    target        TEXT    NOT NULL DEFAULT '',
    title         TEXT    NOT NULL,
    body          TEXT    NOT NULL DEFAULT '',
    is_draft      INTEGER NOT NULL CHECK (is_draft IN (0, 1)),
    is_prerelease INTEGER NOT NULL CHECK (is_prerelease IN (0, 1)),
    -- Who made it; NULL: the server, or an account that is gone.
    author_id     INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    -- When it was published; NULL while it is a draft.
    published_at  INTEGER
);

-- One release per tag and repository.
CREATE UNIQUE INDEX releases_tag ON releases (repository_id, tag_name);
-- The list of a repository, newest first (keyset pagination), with the filters for drafts and pre-releases.
CREATE INDEX releases_list ON releases (repository_id, is_draft, is_prerelease, created_at, id);
CREATE INDEX releases_author ON releases (author_id);
