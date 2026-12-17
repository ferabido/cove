-- The avatar of a repository (E09.16, Gitea's `POST /repos/{owner}/{repo}/avatar`): the re-encoded PNG,
-- kept apart from `repositories` so that reading a repository never loads the picture. Forward-only and in
-- the portable subset of docs/dev/database.md.
CREATE TABLE repository_avatars (
    repository_id INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    content_type  TEXT    NOT NULL,
    data          BLOB    NOT NULL,
    -- Unix milliseconds, UTC.
    updated_at    INTEGER NOT NULL
);
