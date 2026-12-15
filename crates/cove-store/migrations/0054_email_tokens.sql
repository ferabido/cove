-- The links mailed to confirm an address or reset a password (E13.5). Forward-only and in the portable
-- subset of docs/dev/database.md.
--
-- Only the SHA-256 of the token is stored (`token_hash`, hex), so a copy of the database cannot be used to
-- take over an account. A token works once (`used_at`) and until `expires_at`. `purpose` is `verify` (the
-- address `email_id`) or `reset` (a password reset of `user_id`). Expired and used rows are purged by the
-- maintenance job.
CREATE TABLE email_tokens (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    purpose    TEXT    NOT NULL CHECK (purpose IN ('verify', 'reset')),
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    email_id   INTEGER REFERENCES user_emails (id) ON DELETE CASCADE,
    token_hash TEXT    NOT NULL UNIQUE,
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
);

CREATE INDEX email_tokens_user ON email_tokens (user_id, purpose);
CREATE INDEX email_tokens_expires ON email_tokens (expires_at);
