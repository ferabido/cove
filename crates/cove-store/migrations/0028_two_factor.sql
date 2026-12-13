-- Two-factor authentication with a time-based one-time password (E04.8). Forward-only and in the portable
-- subset of docs/dev/database.md.

-- The TOTP secret of a user (20 random bytes). It cannot be hashed (the server computes the codes), so it is
-- protected like the database file itself. A row without `confirmed_at` is an enrolment that was started but
-- not confirmed with a code: it does not count as a second factor. `last_step` is the newest time step
-- (unix seconds / 30) a code was accepted for; an older or equal step is refused (replay protection).
CREATE TABLE user_totp (
    user_id      INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    secret       BLOB    NOT NULL,
    -- Unix milliseconds, UTC.
    created_at   INTEGER NOT NULL,
    confirmed_at INTEGER,
    last_step    INTEGER NOT NULL DEFAULT 0
);

-- Recovery codes: single use, only the SHA-256 hash (lowercase hex) of the normalized code is stored.
CREATE TABLE user_recovery_codes (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    code_hash  TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    used_at    INTEGER
);

CREATE UNIQUE INDEX user_recovery_codes_hash ON user_recovery_codes (user_id, code_hash);

-- A sign-in whose password was right and that waits for the second factor. Its secret value lives only in
-- the browser's cookie (the database keeps the SHA-256 hash); it ends after a few minutes or a few failures.
CREATE TABLE second_factor_challenges (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    token_hash TEXT    NOT NULL,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    failures   INTEGER NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX second_factor_challenges_hash ON second_factor_challenges (token_hash);
CREATE INDEX second_factor_challenges_expires ON second_factor_challenges (expires_at);
CREATE INDEX second_factor_challenges_user ON second_factor_challenges (user_id);
