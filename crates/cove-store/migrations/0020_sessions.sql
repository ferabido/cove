-- Browser sessions (E03.16). Forward-only and in the portable subset of docs/dev/database.md.
--
-- A session is created when a user signs in on a web page. Its id is a random 256-bit value that lives
-- only in the browser's cookie; the database keeps a SHA-256 hash of it (lowercase hex), so a copy of the
-- database does not let anyone take over a session. Signing out or revoking deletes the row.
-- A session ends at `expires_at` (absolute lifetime) or when it was not used for the idle time the
-- service decides (`last_seen_at`, updated at most once a minute). AUTOINCREMENT: session ids appear in
-- the list of a user's sessions and must never be reused.
CREATE TABLE sessions (
    id           INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    session_hash TEXT    NOT NULL,
    -- Unix milliseconds, UTC.
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL
);

CREATE UNIQUE INDEX sessions_hash ON sessions (session_hash);
CREATE INDEX sessions_user ON sessions (user_id);
-- Removing ended sessions.
CREATE INDEX sessions_expires ON sessions (expires_at);
CREATE INDEX sessions_last_seen ON sessions (last_seen_at);
