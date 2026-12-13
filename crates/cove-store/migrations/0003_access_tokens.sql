-- Access tokens (E04.2). Forward-only and in the portable subset of docs/dev/database.md.
--
-- A token value is `cove_` + 40 base62 characters. Only a SHA-256 hash of the whole value (lowercase hex) and
-- a short lookup prefix (its first 8 characters after `cove_`) are stored; the value itself never is.
-- Revoking a token deletes its row, so a revoked token is simply unknown. AUTOINCREMENT because token ids
-- appear in events and must never be reused.
CREATE TABLE access_tokens (
    id           INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users (id),
    name         TEXT    NOT NULL,
    -- Names are unique per user without regard to case; the service stores the lowercase form here.
    lower_name   TEXT    NOT NULL,
    prefix       TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL,
    -- Gitea's comma-separated scope list, normalized by the service (`write:issue,read:repository`).
    scopes       TEXT    NOT NULL,
    read_only    INTEGER NOT NULL CHECK (read_only IN (0, 1)),
    -- Unix milliseconds, UTC. NULL: never expires.
    expires_at   INTEGER,
    created_at   INTEGER NOT NULL,
    -- NULL: never used. Updated at most once a minute.
    last_used_at INTEGER
);

CREATE UNIQUE INDEX access_tokens_user_name ON access_tokens (user_id, lower_name);
-- Lookup of a presented token; the prefix is not unique-critical (the hash decides).
CREATE INDEX access_tokens_prefix ON access_tokens (prefix);

-- The repositories a token is restricted to; a token without rows is not restricted.
-- M03 adds the foreign key on `repository_id` once the `repositories` table exists (the ids are stored
-- without one until then).
CREATE TABLE access_token_repositories (
    token_id      INTEGER NOT NULL REFERENCES access_tokens (id) ON DELETE CASCADE,
    repository_id INTEGER NOT NULL,
    PRIMARY KEY (token_id, repository_id)
);
